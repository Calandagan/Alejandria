use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, MutexGuard};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use alejandria::biblioteca::Biblioteca;
use alejandria::config::{Config, Idioma};
use alejandria::conversaciones::{
    Conversacion, Edicion, ExtractoPrueba, Mensaje, Rol, guardar_copia, leer_copia,
};
use alejandria::documento::serializar;
use alejandria::escriba::http::ProveedorHttp;
use alejandria::escriba::proveedor::{
    FormatoSalida, Proveedor, ProveedorComando, ProveedorFijo, Respuesta, parsear_claude_json,
};
use alejandria::escriba::selector::SelectorProveedor;
use alejandria::escriba::{Escriba, clasificar_prueba, instrucciones, validar_redaccion};
use alejandria::indice::{DocIndexado, Indice, TipoDoc, TipoTrabajo, Uso};
use alejandria::modelo::{
    Acta, Agente, Cambio, EstadoIntegracion, FuenteArchivo, Origen, PaginaComponente,
    ResultadoPrueba, Ubicacion, Verificacion,
};
use alejandria::proyectos::{ProyectoConfig, UbicacionConfig, normalizar};
use alejandria::secretos::{Exclusiones, Filtro};
use alejandria::servicio::herramientas::{Estado, donde_quedamos};
use chrono::{DateTime, Duration as Duracion, Local, TimeZone, Utc};
use serde_json::{Value, json};
use tempfile::TempDir;

const PROYECTO: &str = "piloto";

/// Serializa las pruebas que lanzan `powershell` o `cmd`: con varias a la vez, la máquina se carga
/// y sus límites de 2 a 15 s vencen por la espera, no por el proveedor.
static PROCESOS: Mutex<()> = Mutex::new(());

/// Toma el turno de las pruebas con procesos. Una prueba que falló con el guard tomado no
/// envenena a las demás.
fn turno_de_procesos() -> MutexGuard<'static, ()> {
    PROCESOS.lock().unwrap_or_else(|error| error.into_inner())
}

struct Entorno {
    temporal: TempDir,
    ubicacion: PathBuf,
    ruta_indice: PathBuf,
    /// Donde el vigilante deja las copias: `biblioteca/<slug>/conversaciones`.
    dir_copias: PathBuf,
    escriba: Escriba,
    biblioteca: Biblioteca,
    acta: Acta,
    proveedor: Arc<ProveedorFijo>,
}

/// Datos que una prueba necesita para fabricar sus conversaciones.
struct Contexto {
    ubicacion: String,
    temporal: PathBuf,
    fecha: DateTime<Utc>,
}

struct Opciones {
    verificacion: String,
    sesion: Option<String>,
    herramienta_acta: String,
    cliente_mcp: String,
    con_ficha: bool,
    tope_tokens_diario: u64,
    git: bool,
    carpeta_del_acta: fn(&str) -> String,
    archivos_declarados: Vec<String>,
    archivos_git: Vec<String>,
    copias: Box<dyn FnOnce(&Contexto) -> Vec<Conversacion>>,
}

impl Opciones {
    fn nuevas() -> Opciones {
        Opciones {
            verificacion: String::new(),
            sesion: None,
            herramienta_acta: "codex".into(),
            cliente_mcp: "codex".into(),
            con_ficha: false,
            tope_tokens_diario: 1000,
            git: false,
            carpeta_del_acta: |carpeta| carpeta.to_owned(),
            archivos_declarados: vec!["apps/panel-pc/a.py".into()],
            archivos_git: Vec::new(),
            copias: Box::new(|_| Vec::new()),
        }
    }

    fn con_copias(mut self, copias: impl FnOnce(&Contexto) -> Vec<Conversacion> + 'static) -> Opciones {
        self.copias = Box::new(copias);
        self
    }
}

fn entorno(
    verificacion: &str,
    con_conversacion: bool,
    con_ficha: bool,
    tope_tokens_diario: u64,
    respuestas: impl FnOnce(&Acta, Option<&str>) -> Vec<Result<String, String>>,
) -> Entorno {
    let mut opciones = Opciones::nuevas();
    opciones.verificacion = verificacion.into();
    opciones.con_ficha = con_ficha;
    opciones.tope_tokens_diario = tope_tokens_diario;
    if con_conversacion {
        opciones.sesion = Some("s".into());
        opciones = opciones.con_copias(|contexto| vec![conversacion_base(contexto)]);
    }
    entorno_con(opciones, respuestas)
}

fn conversacion_base(contexto: &Contexto) -> Conversacion {
    Conversacion {
        herramienta: "codex".into(),
        sesion: "s".into(),
        cwd: contexto.ubicacion.clone(),
        rama: Some("main".into()),
        modelo: Some("gpt-ficticio".into()),
        inicio: contexto.fecha - Duracion::minutes(2),
        fin: contexto.fecha,
        mensajes: vec![Mensaje {
            n: 3,
            rol: Rol::Asistente,
            fecha: contexto.fecha,
            texto: "Modifiqué apps/panel-pc/a.py.".into(),
        }],
        ediciones: vec![Edicion {
            ruta: "apps/panel-pc/a.py".into(),
            n_mensaje: 3,
        }],
        pruebas: vec![ExtractoPrueba {
            comando: "pytest tests/test_a.py".into(),
            extracto: "2 passed".into(),
            n_mensaje: 3,
            exit_code: Some(0),
        }],
        tokens: None,
        reconocidos: Default::default(),
        no_reconocidos: Default::default(),
    }
}

/// Una conversación mínima: un mensaje, sin ediciones ni pruebas.
fn conversacion(sesion: &str, cwd: &str, fin: DateTime<Utc>) -> Conversacion {
    Conversacion {
        herramienta: "codex".into(),
        sesion: sesion.into(),
        cwd: cwd.into(),
        rama: Some("main".into()),
        modelo: Some("gpt-ficticio".into()),
        inicio: fin - Duracion::minutes(2),
        fin,
        mensajes: vec![Mensaje {
            n: 1,
            rol: Rol::Asistente,
            fecha: fin,
            texto: "Trabajo de la sesión.".into(),
        }],
        ediciones: Vec::new(),
        pruebas: Vec::new(),
        tokens: None,
        reconocidos: Default::default(),
        no_reconocidos: Default::default(),
    }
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

fn entorno_con(
    opciones: Opciones,
    respuestas: impl FnOnce(&Acta, Option<&str>) -> Vec<Result<String, String>>,
) -> Entorno {
    let temporal = TempDir::new().unwrap();
    let ubicacion_ruta = temporal.path().join("espacio de trabajo");
    fs::create_dir_all(&ubicacion_ruta).unwrap();
    if opciones.git {
        let archivo = ubicacion_ruta.join("apps").join("panel-pc").join("a.py");
        fs::create_dir_all(archivo.parent().unwrap()).unwrap();
        fs::write(&archivo, "linea vieja\n").unwrap();
        git(&ubicacion_ruta, &["init", "-b", "main"]);
        git(&ubicacion_ruta, &["add", "."]);
        git(&ubicacion_ruta, &["commit", "-m", "base"]);
        fs::write(&archivo, "linea vieja\nlinea nueva del cambio\n").unwrap();
    }
    let raiz_biblioteca = temporal.path().join("biblioteca");
    let biblioteca = Biblioteca::abrir(&raiz_biblioteca, Arc::new(Filtro::nuevo())).unwrap();
    let fecha = Utc.with_ymd_and_hms(2026, 12, 5, 15, 30, 12).unwrap();
    let ubicacion = ubicacion_ruta.to_string_lossy().into_owned();
    let acta = biblioteca
        .guardar_acta(Acta {
            id: String::new(),
            proyecto: PROYECTO.into(),
            fecha,
            agente: Agente {
                herramienta: opciones.herramienta_acta.clone(),
                modelo: Some("gpt-ficticio".into()),
            },
            cliente_mcp: opciones.cliente_mcp.clone(),
            carpeta: ubicacion.clone(),
            que_hice: "Actualicé el módulo de ejemplo.".into(),
            por_que: "Para probar el escriba.".into(),
            verificacion_declarada: opciones.verificacion.clone(),
            pendiente: String::new(),
            archivos_declarados: opciones.archivos_declarados.clone(),
            ideas: String::new(),
            sesion: opciones.sesion.clone(),
            ubicacion: Ubicacion {
                carpeta: (opciones.carpeta_del_acta)(&ubicacion),
                rama: Some("main".into()),
                commit: None,
                integracion: EstadoIntegracion::SoloEnCopiaDeTrabajo,
            },
            archivos_git: opciones.archivos_git.clone(),
            archivos_sin_commit: 0,
            secretos_eliminados: 0,
        })
        .unwrap();

    let mut doc_ficha = None;
    let mut documentos_ficha = Vec::new();
    if opciones.con_ficha {
        let ruta = ubicacion_ruta.join("docs").join("arquitectura.md");
        fs::create_dir_all(ruta.parent().unwrap()).unwrap();
        fs::write(&ruta, "Alejandría reúne notas de proyecto.").unwrap();
        documentos_ficha.push("docs/arquitectura.md".into());
        doc_ficha = Some(format!("doc:{}", normalizar(&ruta.to_string_lossy())));
    }

    let proyecto = ProyectoConfig {
        nombre: "Proyecto piloto".into(),
        slug: PROYECTO.into(),
        ubicaciones: vec![UbicacionConfig {
            ruta: ubicacion.clone(),
            tipo: if opciones.git { "git".into() } else { "carpeta".into() },
            rama_principal: Some("main".into()),
        }],
        documentos_extra: Vec::new(),
        documentos_ficha,
        exclusiones: Vec::new(),
        componentes: vec!["motor".into(), "interfaz".into()],
        reconstruccion: Default::default(),
    };

    // El vigilante guarda las copias en `biblioteca/<slug>/conversaciones/<herramienta>/`.
    let dir_copias = biblioteca.raiz().join(PROYECTO).join("conversaciones");
    let contexto = Contexto {
        ubicacion: ubicacion.clone(),
        temporal: temporal.path().to_path_buf(),
        fecha,
    };
    for copia in (opciones.copias)(&contexto) {
        guardar_copia(&copia, PROYECTO, &Filtro::nuevo(), &dir_copias).unwrap();
    }

    let ruta_indice = temporal.path().join("indice.db");
    let indice = Indice::abrir(&ruta_indice).unwrap();
    if let Some(id) = &doc_ficha {
        indice
            .indexar(&DocIndexado {
                id: id.clone(),
                proyecto: PROYECTO.into(),
                tipo: TipoDoc::DocProyecto,
                titulo: "arquitectura.md".into(),
                cuerpo: "Alejandría reúne notas de proyecto.".into(),
                ruta: "docs/arquitectura.md".into(),
                fecha: fecha.to_rfc3339(),
                agente: None,
            })
            .unwrap();
    }

    let proveedor = Arc::new(ProveedorFijo::nuevo(respuestas(&acta, doc_ficha.as_deref())));
    let escriba = Escriba {
        biblioteca: biblioteca.clone(),
        indice,
        proyectos: vec![proyecto],
        proveedor: proveedor.clone(),
        tope_tokens_diario: opciones.tope_tokens_diario,
        trabajos_simultaneos: 1,
        avance: Mutex::new(()),
        exclusiones: Exclusiones::desde(&[], temporal.path()).unwrap(),
        datos: temporal.path().to_path_buf(),
        idioma: Idioma::Es,
    };

    Entorno {
        temporal,
        ubicacion: ubicacion_ruta,
        ruta_indice,
        dir_copias,
        escriba,
        biblioteca,
        acta,
        proveedor,
    }
}

fn respuesta_acta(acta: &Acta) -> String {
    json!({
        "titulo": "Actualización del módulo",
        "cuerpo": format!("Se actualizó el módulo [fuente: acta:{}].", acta.id),
        "componentes": ["motor"]
    })
    .to_string()
}

/// Respuesta válida que además cita `referencia` (una de la conversación).
fn respuesta_citando(acta: &Acta, referencia: &str) -> String {
    json!({
        "titulo": "Actualización del módulo",
        "cuerpo": format!(
            "Se registró el cambio [fuente: acta:{}].\n\nSe tomó de la conversación [fuente: {referencia}].",
            acta.id
        ),
        "componentes": ["motor"]
    })
    .to_string()
}

fn id_cambio(acta: &Acta) -> String {
    format!("C{}", &acta.id[1..])
}

/// Material JSON que el escriba le mandó al proveedor en la llamada `n`.
fn material_enviado(entorno: &Entorno, n: usize) -> Value {
    let instrucciones = &entorno.proveedor.recibido()[n];
    let (_, material) = instrucciones
        .split_once("Material de la acta:\n")
        .expect("las instrucciones llevan el material del acta");
    serde_json::from_str(material).expect("el material es JSON")
}

// ---------------------------------------------------------------------------------------------
// Procesar un acta
// ---------------------------------------------------------------------------------------------

#[test]
fn procesa_acta_y_deduplica() {
    let entorno = entorno("", true, false, 1000, |acta, _| {
        vec![Ok(json!({
            "titulo": "Actualización del módulo",
            "cuerpo": format!(
                "Se registró el cambio [fuente: acta:{}].\n\nSe editó el archivo [fuente: conv:codex:s#m3].",
                acta.id
            ),
            "componentes": ["motor"]
        }).to_string())]
    });

    let uso = entorno
        .escriba
        .procesar_acta(PROYECTO, &entorno.acta.id)
        .unwrap();
    let id_cambio = id_cambio(&entorno.acta);
    let (cambio, _) = entorno.biblioteca.leer_cambio(PROYECTO, &id_cambio).unwrap();
    assert_eq!(uso.tokens_entrada, 10);
    // El archivo está declarado en el acta y editado en la conversación: aparece una sola vez,
    // con la fuente más confiable.
    let coincidencias: Vec<_> = cambio
        .archivos
        .iter()
        .filter(|archivo| archivo.ruta == "apps/panel-pc/a.py")
        .collect();
    assert_eq!(coincidencias.len(), 1, "el archivo debe aparecer una sola vez");
    assert_eq!(coincidencias[0].fuente, FuenteArchivo::Conversacion);
    assert_eq!(cambio.archivos.len(), 1);
    assert_eq!(cambio.verificacion.pruebas.len(), 1);
    assert_eq!(cambio.verificacion.pruebas[0].resultado, ResultadoPrueba::Paso);
    let historial = entorno
        .escriba
        .indice
        .historial_archivo(PROYECTO, "apps/panel-pc/a.py")
        .unwrap();
    assert_eq!(historial.len(), 1, "el historial no debe repetir el archivo");
    assert_eq!(historial[0].cambio_id, id_cambio);
    let instrucciones = entorno.proveedor.recibido();
    assert!(instrucciones[0].contains("\"ediciones\""));
    assert!(instrucciones[0].contains("\"n_mensaje\": 3"));
}

#[test]
fn las_copias_se_buscan_donde_las_deja_el_vigilante() {
    // La copia vive en `biblioteca/<slug>/conversaciones/codex/s.md`.
    let entorno = entorno("", true, false, 1000, |acta, _| vec![Ok(respuesta_citando(acta, "conv:codex:s#m3"))]);
    assert!(entorno.dir_copias.join("codex").join("s.md").is_file());

    entorno.escriba.procesar_acta(PROYECTO, &entorno.acta.id).unwrap();

    let (cambio, _) = entorno
        .biblioteca
        .leer_cambio(PROYECTO, &id_cambio(&entorno.acta))
        .unwrap();
    assert!(cambio.fuentes.contains(&"conv:codex:s#m3".to_owned()));
}

#[test]
fn sesion_de_cliente_generico_encuentra_copia_de_otro_lector_y_usa_su_herramienta() {
    let mut opciones = Opciones::nuevas();
    opciones.sesion = Some("s".into());
    opciones.herramienta_acta = "desconocido".into();
    opciones.cliente_mcp = "rmcp".into();
    let opciones = opciones.con_copias(|contexto| {
        let mut copia = conversacion_base(contexto);
        copia.herramienta = "claude_code".into();
        vec![copia]
    });
    let entorno = entorno_con(opciones, |acta, _| {
        vec![Ok(respuesta_citando(acta, "conv:claude_code:s#m3"))]
    });

    entorno.escriba.procesar_acta(PROYECTO, &entorno.acta.id).unwrap();

    let (cambio, _) = entorno.biblioteca.leer_cambio(PROYECTO, &id_cambio(&entorno.acta)).unwrap();
    assert_eq!(cambio.agente.herramienta, "claude_code");
    assert!(cambio.fuentes.contains(&"conv:claude_code:s#m3".to_owned()));
    assert_eq!(entorno.acta.cliente_mcp, "rmcp");
}

#[test]
fn sin_sesion_y_con_dos_candidatas_el_cambio_marca_conversacion_no_identificada() {
    let mut opciones = Opciones::nuevas();
    opciones.herramienta_acta = "desconocido".into();
    opciones.cliente_mcp = "rmcp".into();
    let opciones = opciones.con_copias(|contexto| {
        let codex = conversacion_base(contexto);
        let mut claude = conversacion_base(contexto);
        claude.herramienta = "claude_code".into();
        claude.sesion = "otra-sesion".into();
        vec![codex, claude]
    });
    let entorno = entorno_con(opciones, |acta, _| vec![Ok(respuesta_acta(acta))]);

    entorno.escriba.procesar_acta(PROYECTO, &entorno.acta.id).unwrap();

    let material = material_enviado(&entorno, 0);
    assert_eq!(material["conversacion_no_identificada"], true);
    let ruta = entorno.biblioteca.raiz().join(PROYECTO).join("cambios")
        .join(entorno.acta.fecha.format("%Y/%m").to_string())
        .join(format!("{}.md", id_cambio(&entorno.acta)));
    let guardado = fs::read_to_string(ruta).unwrap();
    assert!(guardado.contains("conversacion_no_identificada = true"), "{guardado}");
}

#[test]
fn sin_sesion_codex_adjunta_su_copia_tras_una_sesion_de_claude() {
    let opciones = Opciones::nuevas().con_copias(|contexto| {
        let mut claude = conversacion(
            "claude-anterior",
            &contexto.ubicacion,
            contexto.fecha - Duracion::minutes(20),
        );
        claude.herramienta = "claude_code".into();
        vec![claude, conversacion_base(contexto)]
    });
    let entorno = entorno_con(opciones, |acta, _| vec![Ok(respuesta_acta(acta))]);

    entorno.escriba.procesar_acta(PROYECTO, &entorno.acta.id).unwrap();

    let (cambio, _) = entorno.biblioteca.leer_cambio(PROYECTO, &id_cambio(&entorno.acta)).unwrap();
    assert_eq!(
        cambio.verificacion.pruebas.first().map(|prueba| prueba.evidencia.as_str()),
        Some("conv:codex:s#m3")
    );
    assert!(!cambio.conversacion_no_identificada);
}

#[test]
fn sin_sesion_codex_ignora_una_copia_activa_de_claude() {
    let opciones = Opciones::nuevas().con_copias(|contexto| {
        let mut claude = conversacion_base(contexto);
        claude.herramienta = "claude_code".into();
        vec![claude, conversacion_base(contexto)]
    });
    let entorno = entorno_con(opciones, |acta, _| vec![Ok(respuesta_acta(acta))]);

    entorno.escriba.procesar_acta(PROYECTO, &entorno.acta.id).unwrap();

    let (cambio, _) = entorno.biblioteca.leer_cambio(PROYECTO, &id_cambio(&entorno.acta)).unwrap();
    assert_eq!(
        cambio.verificacion.pruebas.first().map(|prueba| prueba.evidencia.as_str()),
        Some("conv:codex:s#m3")
    );
    assert!(!cambio.conversacion_no_identificada);
}

#[test]
fn sin_sesion_un_acta_de_opencode_o_antigravity_solo_se_liga_a_sus_copias() {
    for herramienta in ["opencode", "antigravity"] {
        // Con una copia propia y una de Claude Code que coinciden en carpeta y tiempo, se liga a la
        // propia.
        let mut opciones = Opciones::nuevas();
        opciones.herramienta_acta = herramienta.into();
        opciones.cliente_mcp = herramienta.into();
        let opciones = opciones.con_copias(move |contexto| {
            let mut claude = conversacion_base(contexto);
            claude.herramienta = "claude_code".into();
            let mut propia = conversacion_base(contexto);
            propia.herramienta = herramienta.into();
            propia.sesion = "propia".into();
            vec![claude, propia]
        });
        let entorno = entorno_con(opciones, |acta, _| vec![Ok(respuesta_acta(acta))]);

        entorno.escriba.procesar_acta(PROYECTO, &entorno.acta.id).unwrap();

        let (cambio, _) = entorno.biblioteca.leer_cambio(PROYECTO, &id_cambio(&entorno.acta)).unwrap();
        assert_eq!(cambio.agente.herramienta, herramienta);
        assert_eq!(
            cambio.verificacion.pruebas.first().map(|prueba| prueba.evidencia.clone()),
            Some(format!("conv:{herramienta}:propia#m3"))
        );
        assert!(!cambio.conversacion_no_identificada, "{herramienta}");

        // Sin copia propia queda sin conversación: nunca toma la de Claude Code.
        let mut opciones = Opciones::nuevas();
        opciones.herramienta_acta = herramienta.into();
        opciones.cliente_mcp = herramienta.into();
        let opciones = opciones.con_copias(|contexto| {
            let mut claude = conversacion_base(contexto);
            claude.herramienta = "claude_code".into();
            vec![claude]
        });
        let entorno = entorno_con(opciones, |acta, _| vec![Ok(respuesta_acta(acta))]);

        entorno.escriba.procesar_acta(PROYECTO, &entorno.acta.id).unwrap();

        let (cambio, _) = entorno.biblioteca.leer_cambio(PROYECTO, &id_cambio(&entorno.acta)).unwrap();
        assert_eq!(cambio.agente.herramienta, herramienta);
        assert!(cambio.verificacion.pruebas.is_empty(), "{herramienta}: {:?}", cambio.verificacion);
        assert!(!cambio.conversacion_no_identificada, "{herramienta}");
        let material = material_enviado(&entorno, 0);
        assert_eq!(material["mensajes_recientes"], "", "{herramienta}");
    }
}

#[test]
fn sin_sesion_dos_copias_activas_de_codex_son_ambiguas() {
    let opciones = Opciones::nuevas().con_copias(|contexto| {
        let mut otra = conversacion_base(contexto);
        otra.sesion = "otra".into();
        otra.fin = contexto.fecha + Duracion::minutes(30);
        vec![conversacion_base(contexto), otra]
    });
    let entorno = entorno_con(opciones, |acta, _| vec![Ok(respuesta_acta(acta))]);

    entorno.escriba.procesar_acta(PROYECTO, &entorno.acta.id).unwrap();

    let (cambio, _) = entorno.biblioteca.leer_cambio(PROYECTO, &id_cambio(&entorno.acta)).unwrap();
    assert!(cambio.conversacion_no_identificada);
    assert!(cambio.verificacion.pruebas.is_empty());
}

#[test]
fn una_copia_anterior_al_acta_se_difiere_sin_contar_fallo() {
    let mut opciones = Opciones::nuevas();
    opciones.sesion = Some("s".into());
    let opciones = opciones.con_copias(|contexto| {
        let mut copia = conversacion_base(contexto);
        copia.fin = contexto.fecha - Duracion::minutes(1);
        vec![copia]
    });
    let entorno = entorno_con(opciones, |acta, _| vec![Ok(respuesta_acta(acta))]);
    entorno.escriba.indice.encolar(TipoTrabajo::ProcesarActa, PROYECTO, &entorno.acta.id).unwrap();

    entorno.escriba.procesar_siguiente(Utc::now()).unwrap();

    assert_eq!(entorno.escriba.indice.trabajos_pendientes().unwrap(), 1);
    assert!(entorno.escriba.indice.trabajos_con_error(Some(PROYECTO)).unwrap().is_empty());
    assert!(entorno.proveedor.recibido().is_empty());
}

#[test]
fn ignora_las_copias_de_otro_proyecto() {
    let entorno = entorno("", false, false, 1000, |acta, _| vec![Ok(respuesta_acta(acta))]);
    let ajena = conversacion("s", &entorno.ubicacion.to_string_lossy(), entorno.acta.fecha);
    let otro = entorno.biblioteca.raiz().join("otro").join("conversaciones");
    guardar_copia(&ajena, "otro", &Filtro::nuevo(), &otro).unwrap();

    entorno.escriba.procesar_acta(PROYECTO, &entorno.acta.id).unwrap();

    assert!(!entorno.proveedor.recibido()[0].contains("conv:codex:s"));
}

#[test]
fn rechaza_cita_inventada() {
    let entorno = entorno("", true, false, 1000, |_, _| {
        let respuesta = json!({
            "titulo": "Cita falsa",
            "cuerpo": "Esto no existe [fuente: conv:codex:NOEXISTE#m1].",
            "componentes": ["motor"]
        })
        .to_string();
        vec![Ok(respuesta.clone()), Ok(respuesta)]
    });

    assert!(entorno
        .escriba
        .procesar_acta(PROYECTO, &entorno.acta.id)
        .is_err());
    assert!(entorno.biblioteca.listar_cambios(PROYECTO).unwrap().is_empty());
    assert_eq!(
        entorno.biblioteca.leer_acta(PROYECTO, &entorno.acta.id).unwrap(),
        entorno.acta
    );
    assert_eq!(entorno.proveedor.recibido().len(), 2);
}

#[test]
fn un_encabezado_citado_en_un_mensaje_no_crea_una_referencia() {
    let mut opciones = Opciones::nuevas();
    opciones.sesion = Some("s".into());
    let opciones = opciones.con_copias(|contexto| {
        let mut copia = conversacion_base(contexto);
        // El mensaje cita una línea `### m99` que no es el encabezado estricto de la copia.
        copia.mensajes[0].texto = "Mira esto:\n### m99\ntexto que pretende ser otro mensaje".into();
        vec![copia]
    });
    let entorno = entorno_con(opciones, |acta, _| {
        let respuesta = respuesta_citando(acta, "conv:codex:s#m99");
        vec![Ok(respuesta.clone()), Ok(respuesta)]
    });

    assert!(entorno.escriba.procesar_acta(PROYECTO, &entorno.acta.id).is_err());
    assert!(entorno.biblioteca.listar_cambios(PROYECTO).unwrap().is_empty());
    // La referencia falsa tampoco aparece en la lista que se le da al modelo.
    let material = material_enviado(&entorno, 0);
    let referencias = material["referencias_validas"].as_array().unwrap();
    assert!(referencias.iter().all(|r| r != "conv:codex:s#m99"));
    assert!(referencias.iter().any(|r| r == "conv:codex:s#m3"));
}

#[test]
fn solo_el_encabezado_estricto_parte_los_mensajes_recientes() {
    let mut opciones = Opciones::nuevas();
    opciones.sesion = Some("s".into());
    let opciones = opciones.con_copias(|contexto| {
        let mut copia = conversacion_base(contexto);
        let mensaje = |n: usize, texto: String| Mensaje {
            n,
            rol: Rol::Asistente,
            fecha: contexto.fecha,
            texto,
        };
        // m2 cita una línea `### m99` en el medio. Los tres últimos mensajes no caben en los
        // 12 000 caracteres del material: si la cita partiera m2 en dos, la mitad de abajo sí
        // cabría y el material empezaría en el `### m99` falso.
        copia.mensajes = vec![
            mensaje(1, "a".repeat(3990)),
            mensaje(2, format!("{}
### m99
{}", "b".repeat(1990), "c".repeat(1990))),
            mensaje(3, "d".repeat(3990)),
            mensaje(4, "e".repeat(3990)),
        ];
        copia.ediciones.clear();
        copia.pruebas.clear();
        vec![copia]
    });
    let entorno = entorno_con(opciones, |acta, _| vec![Ok(respuesta_acta(acta))]);

    entorno.escriba.procesar_acta(PROYECTO, &entorno.acta.id).unwrap();

    let material = material_enviado(&entorno, 0);
    let recientes = material["mensajes_recientes"].as_str().unwrap();
    assert!(recientes.starts_with("### m3 "), "empieza con: {:?}", &recientes[..40]);
    assert!(recientes.contains("### m4 "));
    assert!(!recientes.contains("ccc"));
}

#[test]
fn verificacion_solo_declarada() {
    let entorno = entorno("corrí los tests", false, false, 1000, |acta, _| {
        vec![Ok(respuesta_acta(acta))]
    });

    entorno
        .escriba
        .procesar_acta(PROYECTO, &entorno.acta.id)
        .unwrap();
    let (cambio, _) = entorno
        .biblioteca
        .leer_cambio(PROYECTO, &id_cambio(&entorno.acta))
        .unwrap();
    assert_eq!(cambio.verificacion.pruebas.len(), 1);
    assert_eq!(
        cambio.verificacion.pruebas[0].resultado,
        ResultadoPrueba::NoConcluyente
    );
    assert!(cambio.verificacion.pruebas[0]
        .evidencia
        .contains("(declarado, sin evidencia)"));
}

#[test]
fn verificacion_declarada_se_conserva_junto_a_ejecuciones_capturadas() {
    let entorno = entorno("cargo test declarado", true, false, 1000, |acta, _| {
        vec![Ok(respuesta_acta(acta))]
    });

    entorno.escriba.procesar_acta(PROYECTO, &entorno.acta.id).unwrap();

    let (cambio, _) = entorno.biblioteca.leer_cambio(PROYECTO, &id_cambio(&entorno.acta)).unwrap();
    assert_eq!(cambio.verificacion.pruebas.len(), 2);
    assert!(cambio.verificacion.pruebas.iter().any(|prueba| {
        prueba.que == "cargo test declarado"
            && prueba.resultado == ResultadoPrueba::NoConcluyente
            && prueba.evidencia.contains("(declarado, sin evidencia)")
    }));
    assert!(cambio.verificacion.pruebas.iter().any(|prueba| {
        prueba.que == "pytest tests/test_a.py" && prueba.resultado == ResultadoPrueba::Paso
    }));
}

#[test]
fn sin_codigo_de_salida_se_lee_el_texto_de_la_copia() {
    let entorno = entorno("", true, false, 1000, |acta, _| {
        vec![Ok(respuesta_acta(acta))]
    });
    let ruta_copia = entorno.dir_copias.join("codex").join("s.md");
    let (mut encabezado, cuerpo) = leer_copia(&ruta_copia).unwrap();
    encabezado.pruebas[0].exit_code = None;
    encabezado.pruebas[0].extracto = "0 failed, failed 1".into();
    fs::write(&ruta_copia, serializar(&encabezado, &cuerpo).unwrap()).unwrap();

    entorno
        .escriba
        .procesar_acta(PROYECTO, &entorno.acta.id)
        .unwrap();
    let (cambio, _) = entorno
        .biblioteca
        .leer_cambio(PROYECTO, &id_cambio(&entorno.acta))
        .unwrap();
    assert_eq!(cambio.verificacion.pruebas[0].resultado, ResultadoPrueba::Fallo);
}

#[test]
fn conversacion_con_cwd_en_una_subcarpeta_deja_las_rutas_relativas_a_la_ubicacion() {
    let mut opciones = Opciones::nuevas();
    opciones.sesion = Some("s".into());
    opciones.archivos_declarados = Vec::new();
    let opciones = opciones.con_copias(|contexto| {
        let mut copia = conversacion_base(contexto);
        copia.cwd = format!("{}/apps/panel-pc", contexto.ubicacion.replace('\\', "/"));
        // La edición es relativa al `cwd` de la conversación, no a la ubicación.
        copia.ediciones[0].ruta = "a.py".into();
        vec![copia]
    });
    let entorno = entorno_con(opciones, |acta, _| vec![Ok(respuesta_citando(acta, "conv:codex:s#m3"))]);

    entorno.escriba.procesar_acta(PROYECTO, &entorno.acta.id).unwrap();

    let (cambio, _) = entorno
        .biblioteca
        .leer_cambio(PROYECTO, &id_cambio(&entorno.acta))
        .unwrap();
    assert_eq!(cambio.archivos.len(), 1);
    assert_eq!(cambio.archivos[0].ruta, "apps/panel-pc/a.py");
    assert_eq!(cambio.archivos[0].fuente, FuenteArchivo::Conversacion);
    // Las pruebas corrieron en la subcarpeta: `donde` es relativo a la ubicación.
    assert_eq!(cambio.verificacion.pruebas[0].donde, "apps/panel-pc");
    let material = material_enviado(&entorno, 0);
    assert_eq!(material["ediciones"][0]["ruta"], "apps/panel-pc/a.py");
}

#[test]
fn una_edicion_fuera_de_la_ubicacion_se_ignora() {
    let mut opciones = Opciones::nuevas();
    opciones.sesion = Some("s".into());
    let opciones = opciones.con_copias(|contexto| {
        let mut copia = conversacion_base(contexto);
        // Una nota en la carpeta de memoria del agente y una ruta que se escapa con `..`.
        let memoria = contexto.temporal.join("memoria-del-agente").join("notas-privadas.md");
        copia.ediciones.push(Edicion {
            ruta: memoria.to_string_lossy().into_owned(),
            n_mensaje: 3,
        });
        copia.ediciones.push(Edicion {
            ruta: "../fuera-de-la-ubicacion.md".into(),
            n_mensaje: 3,
        });
        vec![copia]
    });
    let entorno = entorno_con(opciones, |acta, _| vec![Ok(respuesta_citando(acta, "conv:codex:s#m3"))]);

    entorno.escriba.procesar_acta(PROYECTO, &entorno.acta.id).unwrap();

    let (cambio, _) = entorno
        .biblioteca
        .leer_cambio(PROYECTO, &id_cambio(&entorno.acta))
        .unwrap();
    let rutas: Vec<_> = cambio.archivos.iter().map(|a| a.ruta.as_str()).collect();
    assert_eq!(rutas, ["apps/panel-pc/a.py"]);
    let instrucciones = &entorno.proveedor.recibido()[0];
    assert!(!instrucciones.contains("notas-privadas"));
    assert!(!instrucciones.contains("fuera-de-la-ubicacion"));
}

#[test]
fn con_sesion_se_elige_la_copia_de_esa_sesion() {
    let mut opciones = Opciones::nuevas().con_copias(|contexto| {
        let fecha = contexto.fecha;
        let mut tres_horas = conversacion("dentro-a", &contexto.ubicacion, fecha - Duracion::hours(3));
        tres_horas.ediciones.push(Edicion { ruta: "apps/panel-pc/dentro-a.py".into(), n_mensaje: 1 });
        // El borde inferior de la ventana (`fecha - 6 h`) cuenta como dentro.
        let mut borde = conversacion("dentro-borde", &contexto.ubicacion, fecha - Duracion::hours(6));
        borde.ediciones.push(Edicion { ruta: "apps/panel-pc/dentro-borde.py".into(), n_mensaje: 1 });
        let mut reciente = conversacion("dentro-b", &contexto.ubicacion, fecha - Duracion::hours(1));
        reciente.ediciones.push(Edicion { ruta: "apps/panel-pc/dentro-b.py".into(), n_mensaje: 1 });
        // Fuera de la ventana: terminó mucho antes, mucho después o en otra ubicación.
        let mut muy_vieja = conversacion("fuera-vieja", &contexto.ubicacion, fecha - Duracion::hours(6) - Duracion::seconds(1));
        muy_vieja.ediciones.push(Edicion { ruta: "apps/panel-pc/fuera-vieja.py".into(), n_mensaje: 1 });
        let mut futura = conversacion("fuera-futura", &contexto.ubicacion, fecha + Duracion::minutes(5) + Duracion::seconds(1));
        futura.ediciones.push(Edicion { ruta: "apps/panel-pc/fuera-futura.py".into(), n_mensaje: 1 });
        let ajena = temporal_ajena(contexto);
        let mut otra_ubicacion = conversacion("fuera-ubicacion", &ajena, fecha);
        otra_ubicacion.ediciones.push(Edicion { ruta: "apps/panel-pc/fuera-ubicacion.py".into(), n_mensaje: 1 });
        vec![tres_horas, borde, reciente, muy_vieja, futura, otra_ubicacion]
    });
    opciones.sesion = Some("dentro-b".into());
    let entorno = entorno_con(opciones, |acta, _| vec![Ok(respuesta_citando(acta, "conv:codex:dentro-b"))]);

    entorno.escriba.procesar_acta(PROYECTO, &entorno.acta.id).unwrap();

    let (cambio, _) = entorno
        .biblioteca
        .leer_cambio(PROYECTO, &id_cambio(&entorno.acta))
        .unwrap();
    let conversacion_elegida: Vec<_> = cambio
        .archivos
        .iter()
        .filter(|a| a.fuente == FuenteArchivo::Conversacion)
        .map(|a| a.ruta.as_str())
        .collect();
    assert_eq!(conversacion_elegida, ["apps/panel-pc/dentro-b.py"]);
}

fn temporal_ajena(contexto: &Contexto) -> String {
    contexto.temporal.join("otra-ubicacion").to_string_lossy().into_owned()
}

#[test]
fn sin_sesion_las_copias_fuera_de_la_ventana_no_se_eligen() {
    let opciones = Opciones::nuevas().con_copias(|contexto| {
        let fecha = contexto.fecha;
        let mut vieja = conversacion("fuera-vieja", &contexto.ubicacion, fecha - Duracion::minutes(10) - Duracion::seconds(1));
        vieja.ediciones.push(Edicion { ruta: "apps/panel-pc/vieja.py".into(), n_mensaje: 1 });
        let mut futura = conversacion("fuera-futura", &contexto.ubicacion, fecha + Duracion::minutes(5));
        futura.ediciones.push(Edicion { ruta: "apps/panel-pc/futura.py".into(), n_mensaje: 1 });
        vec![vieja, futura]
    });
    let entorno = entorno_con(opciones, |acta, _| vec![Ok(respuesta_acta(acta))]);

    entorno.escriba.procesar_acta(PROYECTO, &entorno.acta.id).unwrap();

    let (cambio, _) = entorno
        .biblioteca
        .leer_cambio(PROYECTO, &id_cambio(&entorno.acta))
        .unwrap();
    assert!(cambio.archivos.iter().all(|a| a.fuente == FuenteArchivo::Declarado));
    assert!(!entorno.proveedor.recibido()[0].contains("conv:codex:"));
    assert!(!cambio.conversacion_no_identificada);
}

#[test]
fn conversa_vieja_se_espera_cinco_veces_sin_fallar_y_despues_se_marca_incompleta() {
    let opciones = Opciones::nuevas().con_copias(|contexto| {
        vec![conversacion(
            "s",
            &contexto.ubicacion,
            contexto.fecha - Duracion::minutes(10),
        )]
    });
    let entorno = entorno_con(opciones, |acta, _| vec![Ok(respuesta_acta(acta))]);
    entorno.escriba.indice
        .encolar(TipoTrabajo::ProcesarActa, PROYECTO, &entorno.acta.id)
        .unwrap();
    let ahora = Utc::now();

    for espera in 0..=5 {
        assert!(entorno
            .escriba
            .procesar_siguiente(ahora + Duracion::minutes(i64::from(espera) * 2))
            .unwrap());
        let conexion = rusqlite::Connection::open(&entorno.ruta_indice).unwrap();
        let (estado, intentos, esperas_frescura): (String, i64, i64) = conexion.query_row(
            "SELECT estado, intentos, esperas_frescura FROM trabajos WHERE objetivo = ?1",
            [&entorno.acta.id],
            |fila| Ok((fila.get(0)?, fila.get(1)?, fila.get(2)?)),
        ).unwrap();
        if espera < 5 {
            assert_eq!(estado, "pendiente");
            assert_eq!(intentos, 0, "la espera no cuenta como fallo");
            assert_eq!(esperas_frescura, i64::from(espera + 1));
            assert!(entorno.escriba.indice.trabajos_con_error(None).unwrap().is_empty());
        } else {
            assert_eq!(estado, "terminado");
            assert_eq!(intentos, 0);
            assert_eq!(esperas_frescura, 5);
        }
    }

    let (cambio, _) = entorno.biblioteca
        .leer_cambio(PROYECTO, &id_cambio(&entorno.acta))
        .unwrap();
    assert!(cambio.conversacion_pudo_quedar_incompleta);
}

#[test]
fn sin_sesion_se_adjunta_la_copia_que_siguio_despues_del_acta() {
    let opciones = Opciones::nuevas().con_copias(|contexto| {
        let mut copia = conversacion_base(contexto);
        copia.fin = contexto.fecha + Duracion::minutes(30);
        vec![copia]
    });
    let entorno = entorno_con(opciones, |acta, _| vec![Ok(respuesta_acta(acta))]);

    entorno.escriba.procesar_acta(PROYECTO, &entorno.acta.id).unwrap();

    let (cambio, _) = entorno.biblioteca.leer_cambio(PROYECTO, &id_cambio(&entorno.acta)).unwrap();
    assert_eq!(
        cambio.verificacion.pruebas.first().map(|prueba| prueba.evidencia.as_str()),
        Some("conv:codex:s#m3")
    );
    assert!(!cambio.conversacion_pudo_quedar_incompleta);
}

#[test]
fn la_ultima_corrida_con_evidencia_tapa_a_una_sin_ella() {
    let opciones = Opciones::nuevas().con_copias(|contexto| {
        let mut copia = conversacion_base(contexto);
        let corrida = |comando: &str, extracto: &str, n: usize, codigo: Option<i64>| ExtractoPrueba {
            comando: comando.into(),
            extracto: extracto.into(),
            n_mensaje: n,
            exit_code: codigo,
        };
        copia.pruebas = vec![
            // Una corrida en verde con código de salida y después una sin evidencia.
            corrida("cargo test", "", 14, None),
            corrida("cargo test", "ok", 12, Some(0)),
            // Ninguna corrida con evidencia: queda la última, no concluyente.
            corrida("pytest", "", 5, None),
            corrida("pytest", "  ", 8, None),
            // La última con evidencia es la del extracto, no la de código 1 anterior.
            corrida("cargo build", "", 22, None),
            corrida("cargo build", "x", 20, Some(1)),
            corrida("cargo build", "Finished, 2 passed", 21, None),
            // Mismo mensaje: el orden de salida es por comando.
            corrida("zeta", "1 passed", 30, None),
            corrida("alfa", "1 passed", 30, None),
        ];
        vec![copia]
    });
    let mut opciones = opciones;
    opciones.sesion = Some("s".into());
    let entorno = entorno_con(opciones, |acta, _| vec![Ok(respuesta_acta(acta))]);

    entorno.escriba.procesar_acta(PROYECTO, &entorno.acta.id).unwrap();

    let (cambio, _) = entorno
        .biblioteca
        .leer_cambio(PROYECTO, &id_cambio(&entorno.acta))
        .unwrap();
    let pruebas: Vec<_> = cambio
        .verificacion
        .pruebas
        .iter()
        .map(|p| (p.que.as_str(), p.resultado.clone(), p.evidencia.as_str()))
        .collect();
    assert_eq!(
        pruebas,
        [
            ("alfa", ResultadoPrueba::Paso, "conv:codex:s#m30"),
            ("zeta", ResultadoPrueba::Paso, "conv:codex:s#m30"),
            ("cargo build", ResultadoPrueba::Paso, "conv:codex:s#m21"),
            ("cargo test", ResultadoPrueba::Paso, "conv:codex:s#m12"),
            ("pytest", ResultadoPrueba::NoConcluyente, "conv:codex:s#m8"),
        ]
    );
}

#[test]
fn el_material_para_el_modelo_tiene_tope() {
    let mut opciones = Opciones::nuevas();
    opciones.sesion = Some("s".into());
    opciones.verificacion = "cargo test declarado".into();
    let opciones = opciones.con_copias(|contexto| {
        let mut copia = conversacion_base(contexto);
        copia.mensajes = (1..=250)
            .map(|n| Mensaje {
                n,
                rol: Rol::Asistente,
                fecha: contexto.fecha,
                texto: format!("Mensaje {n}."),
            })
            .collect();
        copia.ediciones = (0..150)
            .map(|i| Edicion { ruta: format!("src/f{i}.py"), n_mensaje: i + 1 })
            .collect();
        copia.pruebas = (0..60)
            .map(|i| ExtractoPrueba {
                comando: format!("prueba-{i:02}"),
                extracto: "1 passed".into(),
                n_mensaje: i + 1,
                exit_code: Some(0),
            })
            .collect();
        vec![copia]
    });
    // Se cita una referencia vieja, que ya no figura en la lista del texto pero sí es válida.
    let entorno = entorno_con(opciones, |acta, _| vec![Ok(respuesta_citando(acta, "conv:codex:s#m1"))]);

    entorno.escriba.procesar_acta(PROYECTO, &entorno.acta.id).unwrap();

    let material = material_enviado(&entorno, 0);
    let referencias = material["referencias_validas"].as_array().unwrap();
    assert!(referencias.len() <= 200, "{} referencias", referencias.len());
    assert!(referencias.iter().any(|r| r == "conv:codex:s#m250"));
    assert!(referencias.iter().any(|r| r == &format!("acta:{}", entorno.acta.id)));
    assert!(referencias.iter().all(|r| r != "conv:codex:s#m1"));
    let ediciones = material["ediciones"].as_array().unwrap();
    assert_eq!(ediciones.len(), 100);
    assert_eq!(ediciones[0]["n_mensaje"], 51);
    assert_eq!(ediciones[99]["n_mensaje"], 150);
    let pruebas = material["pruebas"].as_array().unwrap();
    assert_eq!(pruebas.len(), 50);
    assert_eq!(pruebas[0]["mensaje"], 60);
    assert_eq!(pruebas[48]["mensaje"], 12);
    assert_eq!(pruebas[49]["declaracion"], "cargo test declarado");
    // El cambio guardado conserva todas las pruebas: el tope es solo del material del modelo.
    let (cambio, _) = entorno
        .biblioteca
        .leer_cambio(PROYECTO, &id_cambio(&entorno.acta))
        .unwrap();
    assert_eq!(cambio.verificacion.pruebas.len(), 61);
}

#[test]
fn el_diff_se_envia_aunque_la_ubicacion_del_acta_se_escriba_distinto() {
    let mut opciones = Opciones::nuevas();
    opciones.git = true;
    // Otras barras y otras mayúsculas: la misma carpeta para `normalizar`.
    opciones.carpeta_del_acta = |carpeta| carpeta.replace('\\', "/").to_uppercase();
    let entorno = entorno_con(opciones, |acta, _| vec![Ok(respuesta_acta(acta))]);

    entorno.escriba.procesar_acta(PROYECTO, &entorno.acta.id).unwrap();

    let material = material_enviado(&entorno, 0);
    let diff = material["diff"].as_str().unwrap();
    assert!(diff.contains("+linea nueva del cambio"), "diff recibido: {diff:?}");
}

#[test]
fn un_acta_ya_procesada_no_llama_al_modelo() {
    let mut entorno = entorno("", true, false, 1000, |acta, _| {
        vec![Ok(respuesta_citando(acta, "conv:codex:s#m3"))]
    });
    entorno.escriba.procesar_acta(PROYECTO, &entorno.acta.id).unwrap();
    assert_eq!(entorno.proveedor.recibido().len(), 1);

    // Un índice nuevo y vacío: el cambio está en la biblioteca pero no en el índice.
    entorno.escriba.indice = Indice::abrir(&entorno.temporal.path().join("indice-nuevo.db")).unwrap();
    let uso = entorno.escriba.procesar_acta(PROYECTO, &entorno.acta.id).unwrap();

    assert_eq!(entorno.proveedor.recibido().len(), 1, "no debe volver a pagar al modelo");
    assert_eq!(uso.tokens_entrada, 0);
    assert_eq!(uso.tokens_salida, 0);
    let id = id_cambio(&entorno.acta);
    assert!(entorno.escriba.indice.obtener(&id).unwrap().is_some());
    let historial = entorno
        .escriba
        .indice
        .historial_archivo(PROYECTO, "apps/panel-pc/a.py")
        .unwrap();
    assert_eq!(historial.len(), 1);
    assert_eq!(historial[0].cambio_id, id);
}

// ---------------------------------------------------------------------------------------------
// Clasificación de pruebas sin código de salida
// ---------------------------------------------------------------------------------------------

fn prueba(extracto: &str, exit_code: Option<i64>) -> ExtractoPrueba {
    ExtractoPrueba {
        comando: "prueba".into(),
        extracto: extracto.into(),
        n_mensaje: 1,
        exit_code,
    }
}

#[track_caller]
fn clasifica(extracto: &str, esperado: ResultadoPrueba) {
    assert_eq!(
        clasificar_prueba(&prueba(extracto, None)),
        esperado,
        "extracto: {extracto:?}"
    );
}

#[test]
fn clasifica_salidas_de_cargo() {
    clasifica(
        "running 6 tests\ntest manejo_de_error ... ok\ntest otro ... ok\n\n\
         test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out",
        ResultadoPrueba::Paso,
    );
    clasifica(
        "test a ... ok\ntest b ... FAILED\n\n\
         test result: FAILED. 4 passed; 1 failed; 0 ignored",
        ResultadoPrueba::Fallo,
    );
    clasifica(
        "test result: ok. 3 passed; 10 failed; 0 ignored",
        ResultadoPrueba::Fallo,
    );
    clasifica(
        "   Compiling x v0.1.0\nerror[E0425]: cannot find value `y` in this scope\n --> src/lib.rs:3:5",
        ResultadoPrueba::Fallo,
    );
    clasifica(
        "error: could not compile `x` (lib) due to 1 previous error",
        ResultadoPrueba::Fallo,
    );
    clasifica("test a ... ok", ResultadoPrueba::Paso);
}

#[test]
fn clasifica_salidas_de_pytest() {
    clasifica("============ 2 passed in 0.03s ============", ResultadoPrueba::Paso);
    clasifica("== 5 passed, 10 failed in 1.20s ==", ResultadoPrueba::Fallo);
    clasifica("== 1 failed, 4 passed in 0.50s ==", ResultadoPrueba::Fallo);
    clasifica("== 3 passed, 1 error in 0.10s ==", ResultadoPrueba::Fallo);
    clasifica("1 error in 0.10s", ResultadoPrueba::Fallo);
    clasifica(
        "FAILED tests/test_a.py::test_x - assert 1 == 2\n== 1 failed in 0.1s ==",
        ResultadoPrueba::Fallo,
    );
    clasifica("FAILED tests/test_a.py::test_x - assert 1 == 2", ResultadoPrueba::Fallo);
    clasifica(
        "Traceback (most recent call last):\n  File \"a.py\", line 1, in <module>\nValueError",
        ResultadoPrueba::Fallo,
    );
    clasifica("no tests ran in 0.01s", ResultadoPrueba::NoConcluyente);
}

#[test]
fn clasifica_salidas_de_unittest() {
    clasifica("Ran 3 tests in 0.002s\n\nOK", ResultadoPrueba::Paso);
    clasifica("Ran 3 tests in 0.002s\n\nOK (skipped=1)", ResultadoPrueba::Paso);
    clasifica("test_a (tests.T.test_a) ... ok", ResultadoPrueba::Paso);
    clasifica(
        "FAIL: test_b (tests.T.test_b)\nRan 2 tests in 0.002s\n\nFAILED (failures=1)",
        ResultadoPrueba::Fallo,
    );
    clasifica("FAILED (errors=2)", ResultadoPrueba::Fallo);
    clasifica("FAILED (failures=1, errors=3)", ResultadoPrueba::Fallo);
    clasifica("ERROR: test_c (tests.T.test_c)", ResultadoPrueba::Fallo);
}

#[test]
fn clasifica_los_casos_ambiguos_sin_confundir_palabras() {
    // `ok` dentro de una palabra no es un paso.
    clasifica("token", ResultadoPrueba::NoConcluyente);
    clasifica("el token expiró", ResultadoPrueba::NoConcluyente);
    clasifica("lookup okay", ResultadoPrueba::NoConcluyente);
    clasifica("NOT OK", ResultadoPrueba::NoConcluyente);
    // `0 failed` no es `10 failed`.
    clasifica("0 failed", ResultadoPrueba::Paso);
    clasifica("10 failed", ResultadoPrueba::Fallo);
    clasifica("5 passed, 10 failed", ResultadoPrueba::Fallo);
    clasifica("failed: 3", ResultadoPrueba::Fallo);
    clasifica("Failed = 2", ResultadoPrueba::Fallo);
    clasifica("failed", ResultadoPrueba::NoConcluyente);
    // `0 errors` no es un fallo, pero tampoco una prueba de que haya pasado algo.
    clasifica("0 errors", ResultadoPrueba::NoConcluyente);
    clasifica("Found 0 errors", ResultadoPrueba::NoConcluyente);
    clasifica("5 passed, 0 errors", ResultadoPrueba::Paso);
    clasifica("10 errors", ResultadoPrueba::Fallo);
    clasifica("errors=0", ResultadoPrueba::NoConcluyente);
    // Una cifra en la línea siguiente no pertenece a `failed`.
    clasifica("0 failed\n2 passed", ResultadoPrueba::Paso);
    clasifica("", ResultadoPrueba::NoConcluyente);
    clasifica("  \n ", ResultadoPrueba::NoConcluyente);
}

#[test]
fn el_codigo_de_salida_manda_sobre_el_texto() {
    assert_eq!(clasificar_prueba(&prueba("1 failed", Some(0))), ResultadoPrueba::Paso);
    assert_eq!(clasificar_prueba(&prueba("5 passed", Some(1))), ResultadoPrueba::Fallo);
    assert_eq!(clasificar_prueba(&prueba("", Some(0))), ResultadoPrueba::Paso);
    assert_eq!(clasificar_prueba(&prueba("", Some(2))), ResultadoPrueba::Fallo);
}

// ---------------------------------------------------------------------------------------------
// Proveedores
// ---------------------------------------------------------------------------------------------

#[test]
fn parsea_claude_json() {
    let respuesta = parsear_claude_json(
        r#"{"result":"Listo","usage":{"input_tokens":12,"output_tokens":7},"total_cost_usd":0.25}"#,
    )
    .unwrap();
    assert_eq!(respuesta.texto, "Listo");
    assert_eq!(respuesta.uso.tokens_entrada, 12);
    assert_eq!(respuesta.uso.tokens_salida, 7);
    assert_eq!(respuesta.uso.costo_usd, Some(0.25));
    assert!(parsear_claude_json(
        r#"{"is_error":true,"result":"falló","usage":{"input_tokens":1,"output_tokens":2}}"#
    )
    .is_err());
}

#[test]
fn parsea_claude_json_con_cache_y_razonamiento() {
    let respuesta = parsear_claude_json(
        r#"{"result":"Listo","usage":{"input_tokens":2,"cache_creation_input_tokens":2474,
            "cache_read_input_tokens":3249,"output_tokens":87,"output_tokens_details":{"thinking_tokens":83}},
            "total_cost_usd":0.00057099}"#,
    )
    .unwrap();

    assert_eq!(respuesta.uso, Uso {
        tokens_entrada: 5725,
        tokens_salida: 87,
        costo_usd: Some(0.00057099),
    });
}

#[test]
fn parsea_cache_null_como_cero() {
    let respuesta = parsear_claude_json(
        r#"{"result":"Listo","usage":{"input_tokens":2,"cache_creation_input_tokens":null,
            "cache_read_input_tokens":null,"output_tokens":3}}"#,
    ).unwrap();
    assert_eq!(respuesta.uso.tokens_entrada, 2);
    assert_eq!(respuesta.uso.tokens_salida, 3);
}

struct ProveedorClaudeErrorConUso(&'static str);

impl Proveedor for ProveedorClaudeErrorConUso {
    fn nombre(&self) -> String {
        "claude-json-de-prueba".into()
    }

    fn completar(&self, _: &str) -> anyhow::Result<Respuesta> {
        parsear_claude_json(&json!({
            "is_error": true,
            "result": self.0,
            "usage": {
                "input_tokens": 3,
                "cache_creation_input_tokens": 4,
                "cache_read_input_tokens": null,
                "output_tokens": 5
            },
            "total_cost_usd": 0.0025
        }).to_string())
    }
}

#[test]
fn registra_el_uso_de_una_respuesta_claude_con_error() {
    let mut entorno = entorno("", false, false, 1000, |_, _| Vec::new());
    entorno.escriba.proveedor = Arc::new(ProveedorClaudeErrorConUso("límite del proveedor"));
    entorno.escriba.indice
        .encolar(TipoTrabajo::ProcesarActa, PROYECTO, &entorno.acta.id)
        .unwrap();

    assert!(entorno.escriba.procesar_siguiente(Utc::now()).unwrap());

    let uso = entorno.escriba.indice.uso_del_dia(Local::now().date_naive()).unwrap();
    assert_eq!(uso.tokens_entrada, 7);
    assert_eq!(uso.tokens_salida, 5);
    assert_eq!(uso.costo_usd, Some(0.0025));
}

#[test]
fn registra_el_uso_de_un_error_claude_en_una_ficha_directa() {
    let mut entorno = entorno("", false, true, 1000, |_, documento| {
        vec![Ok(ficha_valida(documento.unwrap()))]
    });
    entorno.escriba.proveedor = Arc::new(ProveedorClaudeErrorConUso("límite del proveedor"));

    let error = entorno.escriba.generar_ficha(PROYECTO).unwrap_err();

    assert!(error.to_string().contains("límite del proveedor"));
    let uso = entorno.escriba.indice.uso_del_dia(Local::now().date_naive()).unwrap();
    assert_eq!(uso.tokens_entrada, 7);
    assert_eq!(uso.tokens_salida, 5);
    assert_eq!(uso.costo_usd, Some(0.0025));
}

#[test]
fn config_escriba_limite_por_defecto() {
    let temporal = TempDir::new().unwrap();
    let ruta = temporal.path().join("alejandria.toml");
    fs::write(
        &ruta,
        "[servidor]\ndireccion = \"127.0.0.1:0\"\n\
         [rutas]\ndatos = \"datos\"\n\
         [vigilante]\nintervalo_conversaciones_seg = 60\nintervalo_documentos_min = 60\ndias_codex = 3\n\
         [fuentes]\nclaude_code = \"~/.claude/projects\"\ncodex = \"~/.codex/sessions\"\n\
         [exclusiones]\npatrones = []\npatrones_pruebas = []\n\
         [escriba]\nprograma = \"cmd\"\nargumentos = []\nformato = \"texto\"\ncarpeta_trabajo = \".\"\ntope_tokens_diario = 500",
    )
    .unwrap();

    let config = Config::cargar(&ruta).unwrap();
    assert_eq!(config.escriba.unwrap().limite_seg, 300);
}

#[test]
fn config_escriba_trabajos_simultaneos_por_defecto_y_valida() {
    let temporal = TempDir::new().unwrap();
    let ruta = temporal.path().join("alejandria.toml");
    let escribir = |extra: &str| {
        fs::write(
            &ruta,
            format!(
                "[servidor]\ndireccion = \"127.0.0.1:0\"\n\
                 [rutas]\ndatos = \"datos\"\n\
                 [vigilante]\nintervalo_conversaciones_seg = 60\nintervalo_documentos_min = 60\ndias_codex = 3\n\
                 [fuentes]\nclaude_code = \"~/.claude/projects\"\ncodex = \"~/.codex/sessions\"\n\
                 [exclusiones]\npatrones = []\npatrones_pruebas = []\n\
                 [escriba]\nprograma = \"cmd\"\nargumentos = []\nformato = \"texto\"\ncarpeta_trabajo = \".\"\ntope_tokens_diario = 500{extra}"
            ),
        )
        .unwrap();
    };

    escribir("");
    assert_eq!(Config::cargar(&ruta).unwrap().escriba.unwrap().trabajos_simultaneos, 1);

    escribir("\ntrabajos_simultaneos = 3");
    assert_eq!(Config::cargar(&ruta).unwrap().escriba.unwrap().trabajos_simultaneos, 3);

    escribir("\ntrabajos_simultaneos = 0");
    let error = Config::cargar(&ruta).err().expect("cero trabajos simultáneos se rechaza");
    assert!(format!("{error:#}").contains("trabajos_simultaneos"), "{error:#}");
}

fn proveedor_de(programa: &str, argumentos: &[&str], carpeta: &Path, limite_seg: u64) -> ProveedorComando {
    ProveedorComando {
        programa: programa.into(),
        argumentos: argumentos.iter().map(|a| (*a).to_owned()).collect(),
        entorno: Vec::new(),
        carpeta_trabajo: carpeta.to_path_buf(),
        formato: FormatoSalida::Texto,
        limite_seg,
    }
}

#[test]
fn comando_eco() {
    let _turno = turno_de_procesos();
    let temporal = TempDir::new().unwrap();
    let proveedor = proveedor_de("cmd", &["/C", "more"], temporal.path(), 5);

    let respuesta = proveedor.completar("texto enviado por stdin").unwrap();
    assert!(respuesta.texto.contains("texto enviado por stdin"));
}

#[test]
fn comando_crea_la_carpeta_de_trabajo_antes_de_ejecutar() {
    let _turno = turno_de_procesos();
    let temporal = TempDir::new().unwrap();
    let carpeta = temporal.path().join("escriba/trabajo nuevo");
    let proveedor = proveedor_de("cmd", &["/C", "more"], &carpeta, 5);

    let respuesta = proveedor.completar("texto enviado por stdin").unwrap();

    assert!(respuesta.texto.contains("texto enviado por stdin"));
    assert!(carpeta.is_dir());
}

#[test]
fn comando_cada_llamada_usa_su_propia_carpeta() {
    let _turno = turno_de_procesos();
    let temporal = TempDir::new().unwrap();
    let carpeta = temporal.path().join("trabajo");
    // Un guion que deja una marca en su carpeta de trabajo si no la encuentra y, si la
    // encuentra, la muestra: dos llamadas a la vez solo devuelven su propia marca si cada
    // una corrió en una carpeta distinta.
    let guion = temporal.path().join("marca.cmd");
    fs::write(
        &guion,
        "@echo off\r\nset /p _entrada=\r\nif exist marca.txt (type marca.txt) else (echo %~1 > marca.txt & echo %~1)\r\n",
    )
    .unwrap();
    let ruta_guion = guion.to_string_lossy().into_owned();
    let proveedores: Vec<Arc<ProveedorComando>> = ["alfa", "beta"]
        .iter()
        .map(|token| Arc::new(proveedor_de("cmd", &["/C", ruta_guion.as_str(), token], &carpeta, 10)))
        .collect();

    let salidas: Vec<String> = std::thread::scope(|hilos| {
        let manejadores: Vec<_> = proveedores
            .iter()
            .map(|proveedor| hilos.spawn(move || proveedor.completar("instrucciones").unwrap().texto))
            .collect();
        manejadores.into_iter().map(|manejador| manejador.join().unwrap()).collect()
    });

    assert!(salidas[0].contains("alfa") && !salidas[0].contains("beta"), "{salidas:?}");
    assert!(salidas[1].contains("beta") && !salidas[1].contains("alfa"), "{salidas:?}");
    assert!(!carpeta.join("marca.txt").exists());
    assert_eq!(
        fs::read_dir(&carpeta).unwrap().count(),
        0,
        "la subcarpeta de cada llamada se borra al terminar"
    );
}

#[test]
fn el_nombre_del_proveedor_no_incluye_la_ruta_del_programa() {
    let temporal = TempDir::new().unwrap();
    let con_ruta = proveedor_de(r"C:\Users\Alguien\AppData\Roaming\npm\claude.cmd", &[], temporal.path(), 5);
    assert_eq!(con_ruta.nombre(), "claude");
    let con_barras = proveedor_de("C:/herramientas/bin/claude.exe", &[], temporal.path(), 5);
    assert_eq!(con_barras.nombre(), "claude");
    let simple = proveedor_de("cmd", &[], temporal.path(), 5);
    assert_eq!(simple.nombre(), "cmd");
}

/// PIDs de los `powershell` vivos cuya línea de comandos contiene `texto`, sin contar la consulta
/// misma. Con `padre` solo cuentan los hijos directos de ese proceso.
fn procesos_powershell(texto: &str, padre: Option<u32>) -> Vec<u32> {
    let filtro_padre = padre.map_or(String::new(), |pid| format!(" -and $_.ParentProcessId -eq {pid}"));
    let guion = format!(
        "Get-CimInstance Win32_Process -Filter \"Name='powershell.exe'\" | \
         Where-Object {{ $_.ProcessId -ne $PID -and $_.CommandLine -like '*{texto}*'{filtro_padre} }} | \
         ForEach-Object {{ $_.ProcessId }}"
    );
    let salida = Command::new("powershell")
        .args(["-NoProfile", "-Command", &guion])
        .output()
        .unwrap();
    String::from_utf8_lossy(&salida.stdout)
        .lines()
        .filter_map(|linea| linea.trim().parse().ok())
        .collect()
}

/// Espera un poco a que el sistema termine de retirar los procesos y devuelve los que sigan vivos.
fn sobrevivientes(texto: &str, padre: Option<u32>) -> Vec<u32> {
    let mut vivos = procesos_powershell(texto, padre);
    for _ in 0..3 {
        if vivos.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_secs(1));
        vivos = procesos_powershell(texto, padre);
    }
    for pid in &vivos {
        let _ = Command::new("taskkill")
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .output();
    }
    vivos
}

fn marca_unica(etiqueta: &str) -> String {
    format!(
        "marca{etiqueta}{}n{}",
        std::process::id(),
        Utc::now().timestamp_nanos_opt().unwrap_or_default()
    )
}

#[test]
fn comando_colgado() {
    let _turno = turno_de_procesos();
    let temporal = TempDir::new().unwrap();
    let proveedor = proveedor_de(
        "powershell",
        &["-NoProfile", "-Command", "Start-Sleep 30"],
        temporal.path(),
        2,
    );
    let inicio = Instant::now();

    assert!(proveedor.completar("espera").is_err());
    assert!(inicio.elapsed() < Duration::from_secs(10));
    // Solo cuentan los `powershell` que lanzó esta prueba, no los del resto del equipo.
    let vivos = sobrevivientes("Start-Sleep 30", Some(std::process::id()));
    assert!(vivos.is_empty(), "sigue vivo el powershell del proveedor: {vivos:?}");
}

#[test]
fn comando_colgado_con_nieto() {
    let _turno = turno_de_procesos();
    let temporal = TempDir::new().unwrap();
    let marca = marca_unica("nieto");
    let guion = format!(
        "$null = Start-Process -FilePath powershell -ArgumentList @('-NoProfile','-Command','Start-Sleep 33 #{marca}') -WindowStyle Hidden; Start-Sleep 33 #{marca}"
    );
    let proveedor = proveedor_de("powershell", &["-NoProfile", "-Command", &guion], temporal.path(), 2);
    let inicio = Instant::now();

    assert!(proveedor.completar("espera").is_err());

    assert!(inicio.elapsed() < Duration::from_secs(10));
    let vivos = sobrevivientes(&marca, None);
    assert!(vivos.is_empty(), "siguen vivos los procesos PowerShell: {vivos:?}");
}

#[test]
fn comando_colgado_con_nieto_huerfano() {
    let _turno = turno_de_procesos();
    // El intermedio (`cmd`) termina enseguida y deja al nieto sin padre vivo: `taskkill /T` ya no
    // puede encontrarlo desde el proceso raíz. El Job Object sí.
    let temporal = TempDir::new().unwrap();
    let marca = marca_unica("huerfano");
    let guion = format!(
        "$null = Start-Process -FilePath cmd -ArgumentList '/c','start','/b','powershell','-NoProfile','-Command','Start-Sleep 34 #{marca}' -WindowStyle Hidden; Start-Sleep 34 #{marca}"
    );
    let proveedor = proveedor_de("powershell", &["-NoProfile", "-Command", &guion], temporal.path(), 3);
    let inicio = Instant::now();

    assert!(proveedor.completar("espera").is_err());

    assert!(inicio.elapsed() < Duration::from_secs(10));
    let vivos = sobrevivientes(&marca, None);
    assert!(vivos.is_empty(), "siguen vivos los procesos PowerShell: {vivos:?}");
}

#[test]
fn un_nieto_que_conserva_los_pipes_no_cuelga_al_proveedor() {
    let _turno = turno_de_procesos();
    // `cmd` termina enseguida, pero `ping` hereda su stdout y sigue vivo ~20 s. El proveedor debe
    // devolver el control sin esperar a que el pipe se cierre por sí solo.
    let temporal = TempDir::new().unwrap();
    let proveedor = proveedor_de("cmd", &["/C", "start", "/b", "ping", "-n", "20", "127.0.0.1"], temporal.path(), 30);
    let inicio = Instant::now();

    let resultado = proveedor.completar("");

    assert!(
        inicio.elapsed() < Duration::from_secs(10),
        "tardó {:?} (resultado: {resultado:?})",
        inicio.elapsed()
    );
}

#[test]
fn la_salida_del_proveedor_tiene_tope_de_8_mib() {
    let _turno = turno_de_procesos();
    let temporal = TempDir::new().unwrap();
    // 9 MiB de `x` en stdout.
    let proveedor = proveedor_de(
        "powershell",
        &[
            "-NoProfile",
            "-Command",
            "[Console]::Out.Write(('x' * 9437184))",
        ],
        temporal.path(),
        60,
    );

    let error = proveedor.completar("").unwrap_err().to_string();

    assert!(error.contains("8 MiB"), "error: {error}");
}

#[test]
fn el_error_del_proveedor_tiene_tope_de_1_mib_y_lo_indica() {
    let _turno = turno_de_procesos();
    let temporal = TempDir::new().unwrap();
    // Unos 1,5 MiB en stderr y un código de salida distinto de cero.
    let proveedor = proveedor_de(
        "powershell",
        &[
            "-NoProfile",
            "-Command",
            "$l = ('e' * 49) + \"`n\"; [Console]::Error.Write($l * 30000); exit 3",
        ],
        temporal.path(),
        60,
    );

    let error = proveedor.completar("").unwrap_err().to_string();

    assert!(error.contains("terminó con"), "error: {error}");
    assert!(error.contains("1 MiB"), "error: {error}");
    assert!(error.len() < 20_000, "el error mide {} bytes", error.len());
}

// ---------------------------------------------------------------------------------------------
// Trabajador
// ---------------------------------------------------------------------------------------------

#[test]
fn trabajador_reintenta() {
    let entorno = entorno("", false, false, 1000, |_, _| vec![Err("falló proveedor".into())]);
    entorno
        .escriba
        .indice
        .encolar(TipoTrabajo::ProcesarActa, PROYECTO, &entorno.acta.id)
        .unwrap();
    let ahora = Utc::now();

    assert!(entorno.escriba.procesar_siguiente(ahora).unwrap());
    assert!(!entorno.escriba.procesar_siguiente(ahora).unwrap());
    // La espera se cuenta desde `max(ahora, Utc::now())`: un poco más de un minuto.
    let reintento = entorno
        .escriba
        .indice
        .tomar_trabajo(ahora + Duracion::minutes(2))
        .unwrap()
        .unwrap();
    assert_eq!(reintento.intentos, 1);
}

/// Hace fallar el trabajo en cada espera de reintento y devuelve la hora del último turno.
fn fallar_hasta_agotar(escriba: &Escriba) -> DateTime<Utc> {
    let mut t = Utc::now();
    for espera in [1, 5, 15, 60, 60] {
        assert!(escriba.procesar_siguiente(t).unwrap());
        t += Duracion::minutes(espera) + Duracion::seconds(5);
    }
    assert!(escriba.procesar_siguiente(t).unwrap());
    t
}

#[test]
fn los_reintentos_usan_las_cinco_esperas_y_el_sexto_fallo_deja_el_error() {
    let entorno = entorno("", false, false, 1000, |_, _| {
        (1..=6).map(|n| Err(format!("fallo {n}"))).collect()
    });
    entorno
        .escriba
        .indice
        .encolar(TipoTrabajo::ProcesarActa, PROYECTO, &entorno.acta.id)
        .unwrap();

    let mut t = Utc::now();
    for espera in [1, 5, 15, 60, 60] {
        assert!(entorno.escriba.procesar_siguiente(t).unwrap());
        assert!(entorno.escriba.indice.trabajos_con_error(Some(PROYECTO)).unwrap().is_empty());
        // Un segundo antes de cumplirse la espera, el reintento todavía no está listo.
        let antes = t + Duracion::minutes(espera) - Duracion::seconds(1);
        assert!(!entorno.escriba.procesar_siguiente(antes).unwrap(), "espera de {espera} min");
        t += Duracion::minutes(espera) + Duracion::seconds(5);
    }
    assert!(entorno.escriba.procesar_siguiente(t).unwrap());

    let errores = entorno.escriba.indice.trabajos_con_error(Some(PROYECTO)).unwrap();
    assert_eq!(errores.len(), 1);
    assert_eq!(errores[0].0.intentos, 6);
    assert!(errores[0].1.contains("fallo 6"));
    assert_eq!(entorno.proveedor.recibido().len(), 6);
}

#[test]
fn un_error_de_validacion_con_timeout_se_agota_en_el_sexto_fallo() {
    let entorno = entorno("", false, false, 1000, |_, _| {
        vec![Ok(json!({
            "titulo": "Cambio",
            "cuerpo": "Se corrigió el timeout de la conexión.",
            "componentes": []
        }).to_string()); 12]
    });
    let indice = &entorno.escriba.indice;
    indice.encolar(TipoTrabajo::ProcesarActa, PROYECTO, &entorno.acta.id).unwrap();

    let mut ahora = Utc::now();
    for espera in [1, 5, 15, 60, 60] {
        assert!(entorno.escriba.procesar_siguiente(ahora).unwrap(), "reintento normal de {espera} min");
        let antes = ahora + Duracion::minutes(espera) - Duracion::seconds(1);
        assert!(!entorno.escriba.procesar_siguiente(antes).unwrap());
        ahora += Duracion::minutes(espera) + Duracion::seconds(5);
    }
    assert!(entorno.escriba.procesar_siguiente(ahora).unwrap());
    let errores = indice.trabajos_con_error(Some(PROYECTO)).unwrap();
    assert_eq!(errores.len(), 1);
    assert_eq!(errores[0].0.intentos, 6);
    assert!(errores[0].1.contains("timeout de la conexión"));
    assert_eq!(entorno.proveedor.recibido().len(), 12);
}

#[test]
fn un_429_en_stderr_reintenta_cada_hora_sin_agotarse() {
    let _turno = turno_de_procesos();
    let mut entorno = entorno("", false, false, 1000, |_, _| Vec::new());
    entorno.escriba.proveedor = Arc::new(proveedor_de(
        "powershell",
        &["-NoProfile", "-Command", "[Console]::Error.WriteLine('HTTP 429'); exit 1"],
        entorno.temporal.path(),
        15,
    ));
    let indice = &entorno.escriba.indice;
    let id = indice
        .encolar(TipoTrabajo::ProcesarActa, PROYECTO, &entorno.acta.id)
        .unwrap();
    let mut ahora = Utc::now() + Duracion::minutes(1);

    for intento in 1..=7 {
        assert!(entorno.escriba.procesar_siguiente(ahora).unwrap());
        let conexion = rusqlite::Connection::open(&entorno.ruta_indice).unwrap();
        let (intentos, esperas, error): (i64, i64, String) = conexion.query_row(
            "SELECT intentos, esperas_disponibilidad, error FROM trabajos WHERE id = ?1",
            [id],
            |fila| Ok((fila.get(0)?, fila.get(1)?, fila.get(2)?)),
        ).unwrap();
        assert_eq!(intentos, 0);
        assert_eq!(esperas, intento);
        assert!(error.contains("429"), "{error}");
        assert!(indice.trabajos_con_error(Some(PROYECTO)).unwrap().is_empty());
        let antes = ahora + Duracion::minutes(60) - Duracion::seconds(1);
        assert!(!entorno.escriba.procesar_siguiente(antes).unwrap(), "debe esperar 60 minutos");
        ahora += Duracion::minutes(60);
    }
    assert_eq!(indice.trabajos_pendientes().unwrap(), 1);
}

#[test]
fn barrido_repara_un_acta_sin_fila_de_trabajo_sin_duplicarla() {
    let entorno = entorno("", false, false, 1000, |_, _| Vec::new());
    rusqlite::Connection::open(&entorno.ruta_indice)
        .unwrap()
        .execute("DELETE FROM trabajos", [])
        .unwrap();

    assert_eq!(entorno.escriba.barrer_actas_huerfanas().unwrap(), 1);
    assert_eq!(entorno.escriba.barrer_actas_huerfanas().unwrap(), 0);
    assert_eq!(entorno.escriba.indice.trabajos_pendientes().unwrap(), 1);
}

#[test]
fn el_prompt_no_repite_la_lista_cruda_de_archivos_declarados() {
    let mut opciones = Opciones::nuevas();
    opciones.archivos_declarados = (0..1000)
        .map(|indice| format!("ruta-masiva-{indice:04}.rs"))
        .collect();
    let entorno = entorno_con(opciones, |acta, _| {
        vec![Ok(json!({
            "titulo": "Cambio",
            "cuerpo": format!("Cambio [fuente: acta:{}].", acta.id),
            "componentes": []
        }).to_string())]
    });
    entorno.escriba.procesar_acta(PROYECTO, &entorno.acta.id).unwrap();

    let prompt = &entorno.proveedor.recibido()[0];
    assert!(!prompt.contains("ruta-masiva-0000.rs"));
    assert!(!prompt.contains("ruta-masiva-0999.rs"));
}

/// El JSON de material que el prompt manda después de la instrucción.
fn material_del_prompt(prompt: &str) -> Value {
    let material = prompt
        .split_once("Material de la acta:\n")
        .expect("falta el material de la acta")
        .1;
    serde_json::from_str(material).unwrap()
}

#[test]
fn el_prompt_conserva_los_archivos_git_del_acta() {
    let mut opciones = Opciones::nuevas();
    opciones.archivos_git = vec!["apps/panel-pc/a.py".into()];
    let entorno = entorno_con(opciones, |acta, _| {
        vec![Ok(json!({
            "titulo": "Cambio",
            "cuerpo": format!("Se tocó apps/panel-pc/a.py [fuente: acta:{}].", acta.id),
            "componentes": []
        })
        .to_string())]
    });
    entorno.escriba.procesar_acta(PROYECTO, &entorno.acta.id).unwrap();

    let material = material_del_prompt(&entorno.proveedor.recibido()[0]);
    // La lista cruda de declarados no va, pero la de git sí: vaciarla se leía como «no hay».
    assert_eq!(material["acta"]["archivos_declarados"], json!([]));
    assert_eq!(material["acta"]["archivos_git"], json!(["apps/panel-pc/a.py"]));
    let archivos = material["archivos"].as_array().unwrap();
    assert!(
        archivos.iter().any(|archivo| archivo["ruta"] == "apps/panel-pc/a.py"),
        "{archivos:#?}"
    );
}

/// Proveedor que falla con una causa larga que contiene un secreto.
struct ProveedorConCausa;

impl Proveedor for ProveedorConCausa {
    fn nombre(&self) -> String {
        "con-causa".into()
    }

    fn completar(&self, _: &str) -> anyhow::Result<Respuesta> {
        let causa = format!(
            "causa raíz con la llave sk-CANARIOabcdefghijklmnopqrstuvwxyz0123456789 {}",
            "x".repeat(5000)
        );
        Err(anyhow::anyhow!(causa).context("falló la llamada"))
    }
}

#[test]
fn el_error_guardado_esta_filtrado_trae_la_causa_y_mide_a_lo_sumo_2000_caracteres() {
    let mut entorno = entorno("", false, false, 1000, |_, _| Vec::new());
    entorno.escriba.proveedor = Arc::new(ProveedorConCausa);
    entorno
        .escriba
        .indice
        .encolar(TipoTrabajo::ProcesarActa, PROYECTO, &entorno.acta.id)
        .unwrap();

    fallar_hasta_agotar(&entorno.escriba);

    let errores = entorno.escriba.indice.trabajos_con_error(Some(PROYECTO)).unwrap();
    assert_eq!(errores.len(), 1);
    let error = &errores[0].1;
    assert!(error.chars().count() <= 2000, "mide {} caracteres", error.chars().count());
    assert!(!error.contains("CANARIO"), "el secreto no debe guardarse: {error}");
    assert!(error.contains("falló la llamada"));
    assert!(error.contains("causa raíz"), "falta la causa: {error}");
}

/// Proveedor que entra en pánico la primera vez y después responde con un `ProveedorFijo`.
struct ProveedorPanicoUnaVez {
    fijo: ProveedorFijo,
    ya_entro_en_panico: AtomicBool,
}

impl Proveedor for ProveedorPanicoUnaVez {
    fn nombre(&self) -> String {
        "panico".into()
    }

    fn completar(&self, instrucciones: &str) -> anyhow::Result<Respuesta> {
        if !self.ya_entro_en_panico.swap(true, Ordering::SeqCst) {
            panic!("proveedor roto a propósito");
        }
        self.fijo.completar(instrucciones)
    }
}

struct ProveedorSiemprePanico;

impl Proveedor for ProveedorSiemprePanico {
    fn nombre(&self) -> String {
        "siempre-panico".into()
    }

    fn completar(&self, _: &str) -> anyhow::Result<Respuesta> {
        panic!("proveedor roto a propósito");
    }
}

#[test]
fn un_panico_del_proveedor_deja_el_trabajo_fallido_con_reintento() {
    let mut entorno = entorno("", false, false, 1000, |_, _| Vec::new());
    let acta = entorno.acta.clone();
    entorno.escriba.proveedor = Arc::new(ProveedorPanicoUnaVez {
        fijo: ProveedorFijo::nuevo(vec![Ok(respuesta_acta(&acta))]),
        ya_entro_en_panico: AtomicBool::new(false),
    });
    entorno
        .escriba
        .indice
        .encolar(TipoTrabajo::ProcesarActa, PROYECTO, &acta.id)
        .unwrap();
    let ahora = Utc::now();

    // El pánico no tumba al trabajador: se vuelve un fallo con reintento a futuro.
    assert!(entorno.escriba.procesar_siguiente(ahora).unwrap());
    assert!(entorno.escriba.indice.trabajos_con_error(Some(PROYECTO)).unwrap().is_empty());
    assert!(!entorno.escriba.procesar_siguiente(ahora).unwrap());

    // El siguiente turno funciona y termina el trabajo.
    assert!(entorno.escriba.procesar_siguiente(ahora + Duracion::minutes(2)).unwrap());
    assert!(entorno.biblioteca.leer_cambio(PROYECTO, &id_cambio(&acta)).is_ok());
    assert_eq!(
        entorno.escriba.indice.uso_del_dia((ahora + Duracion::minutes(2)).with_timezone(&Local).date_naive()).unwrap().tokens_entrada,
        10
    );
}

#[test]
fn el_mensaje_del_panico_queda_en_el_error_del_trabajo() {
    let mut entorno = entorno("", false, false, 1000, |_, _| Vec::new());
    entorno.escriba.proveedor = Arc::new(ProveedorSiemprePanico);
    entorno
        .escriba
        .indice
        .encolar(TipoTrabajo::ProcesarActa, PROYECTO, &entorno.acta.id)
        .unwrap();

    fallar_hasta_agotar(&entorno.escriba);

    let errores = entorno.escriba.indice.trabajos_con_error(Some(PROYECTO)).unwrap();
    assert_eq!(errores.len(), 1);
    assert!(errores[0].1.contains("proveedor roto a propósito"), "error: {}", errores[0].1);
}

/// Proveedor que, mientras trabaja, devuelve el trabajo a `pendiente` por otra conexión: así
/// marcarlo como terminado falla, como si el índice hubiera dado un error.
struct ProveedorQueSoltaElTrabajo {
    fijo: ProveedorFijo,
    ruta_indice: PathBuf,
}

impl Proveedor for ProveedorQueSoltaElTrabajo {
    fn nombre(&self) -> String {
        "suelta".into()
    }

    fn completar(&self, instrucciones: &str) -> anyhow::Result<Respuesta> {
        let otra_conexion = Indice::abrir(&self.ruta_indice)?;
        otra_conexion.recuperar_en_curso()?;
        self.fijo.completar(instrucciones)
    }
}

#[test]
fn si_marcar_el_trabajo_falla_se_devuelve_el_error_y_el_siguiente_turno_se_recupera() {
    let mut entorno = entorno("", false, false, 1000, |_, _| Vec::new());
    let acta = entorno.acta.clone();
    entorno.escriba.proveedor = Arc::new(ProveedorQueSoltaElTrabajo {
        fijo: ProveedorFijo::nuevo(vec![Ok(respuesta_acta(&acta))]),
        ruta_indice: entorno.ruta_indice.clone(),
    });
    entorno
        .escriba
        .indice
        .encolar(TipoTrabajo::ProcesarActa, PROYECTO, &acta.id)
        .unwrap();
    let ahora = Utc::now();

    // `terminar_trabajo` falla (el trabajo ya no está en curso), se reintenta una vez y el
    // error sube: el bucle de `correr` lo anota y sigue.
    assert!(entorno.escriba.procesar_siguiente(ahora).is_err());

    // El cambio ya estaba guardado: el segundo turno no vuelve a llamar al modelo.
    assert!(entorno.escriba.procesar_siguiente(ahora).unwrap());
    assert!(entorno.biblioteca.leer_cambio(PROYECTO, &id_cambio(&acta)).is_ok());
}

#[test]
fn respeta_tope_diario() {
    let entorno = entorno("", false, false, 10, |_, _| vec![Ok(String::new())]);
    entorno
        .escriba
        .indice
        .encolar(TipoTrabajo::Ficha, PROYECTO, PROYECTO)
        .unwrap();
    let trabajo = entorno
        .escriba
        .indice
        .tomar_trabajo(Utc::now())
        .unwrap()
        .unwrap();
    entorno
        .escriba
        .indice
        .terminar_trabajo(
            trabajo.id,
            &Uso {
                tokens_entrada: 10,
                tokens_salida: 5,
                costo_usd: None,
            },
        )
        .unwrap();

    assert!(!entorno.escriba.procesar_siguiente(Utc::now()).unwrap());
    assert!(entorno.proveedor.recibido().is_empty());
}

#[test]
fn el_uso_de_respuestas_rechazadas_frena_los_reintentos_del_dia() {
    let entorno = entorno("", false, false, 30, |acta, _| {
        let invalida = Ok(respuesta_citando(acta, "conv:codex:NOEXISTE#m1"));
        vec![invalida.clone(), invalida, Ok(respuesta_acta(acta))]
    });
    let indice = &entorno.escriba.indice;
    let id = indice.encolar(TipoTrabajo::ProcesarActa, PROYECTO, &entorno.acta.id).unwrap();
    let dia_siguiente = Local::now().date_naive().succ_opt().unwrap();
    let ahora = dia_siguiente.and_hms_opt(12, 0, 0).unwrap().and_utc();
    let dia = ahora.with_timezone(&Local).date_naive();

    assert!(entorno.escriba.procesar_siguiente(ahora).unwrap());
    assert_eq!(entorno.proveedor.recibido().len(), 2);
    assert_eq!(indice.uso_del_dia(dia).unwrap(), Uso {
        tokens_entrada: 20,
        tokens_salida: 10,
        costo_usd: None,
    });
    assert!(!entorno.escriba.procesar_siguiente(ahora + Duracion::minutes(2)).unwrap());
    assert_eq!(entorno.proveedor.recibido().len(), 2);

    let manana = ahora + Duracion::days(1);
    assert!(entorno.escriba.procesar_siguiente(manana).unwrap());
    assert_eq!(entorno.proveedor.recibido().len(), 3);
    assert_eq!(indice.uso_del_dia(dia).unwrap().tokens_entrada, 20);
    assert_eq!(indice.uso_del_dia(manana.with_timezone(&Local).date_naive()).unwrap().tokens_entrada, 10);
    let conexion = rusqlite::Connection::open(&entorno.ruta_indice).unwrap();
    let trabajo: (String, i64, i64) = conexion.query_row(
        "SELECT estado, tokens_entrada, tokens_salida FROM trabajos WHERE id = ?1",
        [id],
        |fila| Ok((fila.get(0)?, fila.get(1)?, fila.get(2)?)),
    ).unwrap();
    assert_eq!(trabajo, ("terminado".into(), 30, 15));
}

#[test]
fn el_tope_diario_frena_la_correccion_de_una_respuesta_rechazada() {
    let entorno = entorno("", false, false, 15, |acta, _| {
        vec![Ok(respuesta_citando(acta, "conv:codex:NOEXISTE#m1")), Ok(respuesta_acta(acta))]
    });
    entorno.escriba.indice.encolar(TipoTrabajo::ProcesarActa, PROYECTO, &entorno.acta.id).unwrap();

    assert!(entorno.escriba.procesar_siguiente(Utc::now()).unwrap());

    assert_eq!(entorno.proveedor.recibido().len(), 1);
    assert_eq!(entorno.escriba.indice.trabajos_pendientes().unwrap(), 1);
}

// ---------------------------------------------------------------------------------------------
// Ficha
// ---------------------------------------------------------------------------------------------

fn ficha_valida(referencia: &str) -> String {
    format!(
        "# Qué es\n\nAlejandría reúne información [fuente: {referencia}].\n\n# Componentes\n\nContiene el motor [fuente: {referencia}].\n\n# Estado y reglas clave\n\nLa ficha resume documentación [fuente: {referencia}]."
    )
}

#[test]
fn generar_ficha_cita_documentos() {
    let entorno = entorno("", false, true, 1000, |_, documento| {
        vec![Ok(ficha_valida(documento.unwrap()))]
    });

    let uso = entorno.escriba.generar_ficha(PROYECTO).unwrap();
    assert_eq!(uso.tokens_entrada, 10);
    assert!(entorno
        .biblioteca
        .leer_ficha(PROYECTO)
        .unwrap()
        .unwrap()
        .contains("# Estado y reglas clave"));
}

#[test]
fn la_ficha_directa_registra_el_uso_sin_entrar_en_la_cola() {
    let entorno = entorno("", false, true, 1000, |_, documento| {
        vec![Ok(ficha_valida(documento.unwrap()))]
    });
    let antes = Utc::now();

    let uso = entorno.escriba.generar_ficha(PROYECTO).unwrap();

    let ruta = &entorno.ruta_indice;
    let conexion = rusqlite::Connection::open(ruta).unwrap();
    let trabajo: (String, String, String, String, String, i64, i64) = conexion.query_row(
        "SELECT tipo, proyecto, objetivo, estado, terminado, tokens_entrada, tokens_salida FROM trabajos",
        [],
        |fila| Ok((fila.get(0)?, fila.get(1)?, fila.get(2)?, fila.get(3)?, fila.get(4)?, fila.get(5)?, fila.get(6)?)),
    ).unwrap();
    assert_eq!(trabajo.0, "ficha");
    assert_eq!(trabajo.1, PROYECTO);
    assert_eq!(trabajo.2, PROYECTO);
    assert_eq!(trabajo.3, "terminado");
    let terminado = DateTime::parse_from_rfc3339(&trabajo.4).unwrap().to_utc();
    assert!(terminado >= antes && terminado <= Utc::now());
    assert_eq!((trabajo.5, trabajo.6), (10, 5));
    let otra_conexion = Indice::abrir(ruta).unwrap();
    assert_eq!(otra_conexion.uso_del_dia(terminado.with_timezone(&Local).date_naive()).unwrap(), uso);
    assert!(otra_conexion.tomar_trabajo(Utc::now()).unwrap().is_none());
}

#[test]
fn la_ficha_directa_con_el_tope_alcanzado_no_llama_al_proveedor() {
    let entorno = entorno("", false, true, 15, |_, documento| {
        vec![Ok(ficha_valida(documento.unwrap()))]
    });
    let indice = &entorno.escriba.indice;
    let ahora = Utc::now();
    let id = indice.encolar(TipoTrabajo::Ficha, PROYECTO, PROYECTO).unwrap();
    indice.tomar_trabajo(ahora).unwrap().unwrap();
    indice.terminar_trabajo(id, &Uso {
        tokens_entrada: 10,
        tokens_salida: 5,
        costo_usd: None,
    }).unwrap();

    let error = entorno.escriba.generar_ficha(PROYECTO).unwrap_err();

    assert!(error.to_string().contains("tope diario"), "{error:#}");
    assert!(entorno.proveedor.recibido().is_empty());
}

#[test]
fn la_ficha_directa_se_rechaza_si_hay_una_ficha_en_curso() {
    let entorno = entorno("", false, true, 1000, |_, documento| {
        vec![Ok(ficha_valida(documento.unwrap()))]
    });
    let indice = &entorno.escriba.indice;
    indice.encolar(TipoTrabajo::Ficha, PROYECTO, PROYECTO).unwrap();
    indice.tomar_trabajo(Utc::now()).unwrap().unwrap();

    let error = entorno.escriba.generar_ficha(PROYECTO).unwrap_err();

    assert!(
        error.to_string().contains(&format!("Ya hay una ficha en curso para {PROYECTO}")),
        "{error:#}"
    );
    assert!(error.to_string().contains("inténtalo cuando termine"), "{error:#}");
    assert!(entorno.proveedor.recibido().is_empty(), "no debe llamar al proveedor");
    assert!(entorno.biblioteca.leer_ficha(PROYECTO).unwrap().is_none());
}

#[test]
fn la_ficha_directa_se_rechaza_si_hay_un_armado_de_ficha_en_curso() {
    let entorno = entorno("", false, true, 1000, |_, documento| {
        vec![Ok(ficha_valida(documento.unwrap()))]
    });
    let indice = &entorno.escriba.indice;
    indice.encolar(TipoTrabajo::ReconstruirArmado, PROYECTO, "ficha").unwrap();
    indice.tomar_trabajo(Utc::now()).unwrap().unwrap();

    let error = entorno.escriba.generar_ficha(PROYECTO).unwrap_err();

    assert!(
        error.to_string().contains(&format!("Ya hay una ficha en curso para {PROYECTO}")),
        "{error:#}"
    );
    assert!(entorno.proveedor.recibido().is_empty(), "no debe llamar al proveedor");
    assert!(entorno.biblioteca.leer_ficha(PROYECTO).unwrap().is_none());
}

#[test]
fn la_ficha_directa_no_choca_con_un_armado_que_no_escribe_la_ficha() {
    let entorno = entorno("", false, true, 1000, |_, documento| {
        vec![Ok(ficha_valida(documento.unwrap()))]
    });
    let indice = &entorno.escriba.indice;
    indice.encolar(TipoTrabajo::ReconstruirArmado, PROYECTO, "componente:motor").unwrap();
    indice.tomar_trabajo(Utc::now()).unwrap().unwrap();

    let uso = entorno.escriba.generar_ficha(PROYECTO).unwrap();

    assert_eq!(uso.tokens_entrada, 10);
    assert!(entorno.biblioteca.leer_ficha(PROYECTO).unwrap().is_some());
}

#[test]
fn la_ficha_se_reintenta_con_el_error_de_validacion() {
    let entorno = entorno("", false, true, 1000, |_, documento| {
        let referencia = documento.unwrap();
        vec![
            // Primer intento: la cita no es la referencia literal del documento.
            Ok(ficha_valida("doc:inventado.md")),
            Ok(ficha_valida(referencia)),
        ]
    });

    let uso = entorno.escriba.generar_ficha(PROYECTO).unwrap();

    let recibido = entorno.proveedor.recibido();
    assert_eq!(recibido.len(), 2);
    // La corrección repite la respuesta anterior y, después, el error que nombra la cita inválida.
    let (anterior, error) = recibido[1].rsplit_once("no pasó la validación").expect("falta el error");
    assert!(anterior.contains(&ficha_valida("doc:inventado.md")), "{}", recibido[1]);
    assert!(error.contains("doc:inventado.md"), "{}", recibido[1]);
    // El uso de los dos intentos se suma.
    assert_eq!(uso.tokens_entrada, 20);
    assert!(entorno.biblioteca.leer_ficha(PROYECTO).unwrap().is_some());
}

#[test]
fn la_ficha_demasiado_larga_se_reintenta_con_el_error_de_largo() {
    let entorno = entorno("", false, true, 1000, |_, documento| {
        let referencia = documento.unwrap();
        let larga = format!("{}\n\n{}", ficha_valida(referencia), format!("Relleno [fuente: {referencia}].\n\n").repeat(200));
        vec![Ok(larga), Ok(ficha_valida(referencia))]
    });

    entorno.escriba.generar_ficha(PROYECTO).unwrap();

    let recibido = entorno.proveedor.recibido();
    assert_eq!(recibido.len(), 2);
    let (_, error) = recibido[1].rsplit_once("no pasó la validación").expect("falta el error");
    assert!(error.contains("supera el máximo de 4000"), "el reintento debe decir el máximo");
}

#[test]
fn la_ficha_que_sigue_mal_tras_el_reintento_falla_y_no_se_guarda() {
    let entorno = entorno("", false, true, 1000, |_, _| {
        vec![Ok(ficha_valida("doc:inventado.md")), Ok(ficha_valida("doc:inventado.md"))]
    });

    let dia = Local::now().date_naive();
    assert!(entorno.escriba.generar_ficha(PROYECTO).is_err());

    assert_eq!(entorno.proveedor.recibido().len(), 2);
    assert!(entorno.biblioteca.leer_ficha(PROYECTO).unwrap().is_none());
    assert_eq!(entorno.escriba.indice.uso_del_dia(dia).unwrap().tokens_entrada, 20);
}

#[test]
fn la_ficha_envuelta_en_un_bloque_de_codigo_se_desenvuelve() {
    let entorno = entorno("", false, true, 1000, |_, documento| {
        vec![Ok(format!("```markdown\n{}\n```", ficha_valida(documento.unwrap())))]
    });

    entorno.escriba.generar_ficha(PROYECTO).unwrap();

    let ficha = entorno.biblioteca.leer_ficha(PROYECTO).unwrap().unwrap();
    assert!(!ficha.contains("```"));
    assert!(ficha.starts_with("# Qué es"));
}

#[test]
fn las_instrucciones_piden_citar_la_referencia_literal_y_el_largo_maximo() {
    assert!(instrucciones::FICHA.contains("referencia"));
    assert!(instrucciones::FICHA.contains("literal"));
    assert!(instrucciones::FICHA.contains("4000"));
    assert!(instrucciones::ACTA.contains("sin bloque de código"));
    assert!(instrucciones::ACTA.contains("una sola referencia"));
    assert!(instrucciones::ACTA.contains("dos citas"));

    let entorno = entorno("", false, true, 1000, |_, documento| {
        vec![Ok(ficha_valida(documento.unwrap()))]
    });
    entorno.escriba.generar_ficha(PROYECTO).unwrap();
    assert!(entorno.proveedor.recibido()[0].contains(instrucciones::FICHA));
}

// ---------------------------------------------------------------------------------------------
// Regla del notario
// ---------------------------------------------------------------------------------------------

fn referencias() -> HashSet<String> {
    ["acta:A-1", "conv:codex:s#m3", "commit:abc123", "doc:f:/a, b/leeme.md"]
        .into_iter()
        .map(str::to_owned)
        .collect()
}

#[track_caller]
fn es_valida(cuerpo: &str) {
    if let Err(error) = validar_redaccion(cuerpo, &referencias()) {
        panic!("se esperaba que pasara: {cuerpo:?}\nerror: {error}");
    }
}

#[track_caller]
fn es_rechazada(cuerpo: &str) -> String {
    match validar_redaccion(cuerpo, &referencias()) {
        Ok(()) => panic!("se esperaba que fallara: {cuerpo:?}"),
        Err(error) => error,
    }
}

#[test]
fn valida_redaccion_por_parrafo() {
    let referencias = HashSet::from(["acta:A-1".to_owned()]);
    assert!(validar_redaccion(
        "# Título\n\nHecho [fuente: acta:A-1].\n\nCriterio propio (deducción).",
        &referencias
    )
    .is_ok());
    assert!(validar_redaccion("Hecho [fuente: acta:NOEXISTE].", &referencias).is_err());
}

#[test]
fn cada_item_de_lista_necesita_su_propia_cita() {
    for marca in ["-", "*", "+"] {
        let error = es_rechazada(&format!("{marca} A [fuente: acta:A-1]\n{marca} B inventado"));
        assert!(error.contains("B inventado"), "el error debe mostrar el ítem: {error}");
        es_valida(&format!("{marca} A [fuente: acta:A-1]\n{marca} B [fuente: conv:codex:s#m3]"));
        es_valida(&format!("{marca} A [fuente: acta:A-1]\n{marca} B es mi criterio (deducción)"));
    }
    es_rechazada("1. A [fuente: acta:A-1]\n2. B inventado");
    es_rechazada("1) A [fuente: acta:A-1]\n2) B inventado");
    es_valida("1. A [fuente: acta:A-1]\n2. B [fuente: acta:A-1]");
    // También con listas anidadas y con saltos de línea de Windows.
    es_rechazada("- A [fuente: acta:A-1]\n  - B inventado");
    es_valida("- A [fuente: acta:A-1]\n  - B [fuente: acta:A-1]");
    es_rechazada("- A [fuente: acta:A-1]\r\n- B inventado");
}

#[test]
fn las_lineas_sangradas_continuan_el_item() {
    es_valida("- A empieza aquí\n  y termina con la cita [fuente: acta:A-1]");
    es_rechazada("- A [fuente: acta:A-1]\nB inventado sin sangría");
    es_rechazada("- A empieza aquí\n  y termina sin cita");
}

#[test]
fn los_items_vacios_y_las_reglas_horizontales_no_piden_cita() {
    es_valida("Hecho [fuente: acta:A-1].\n\n-\n*\n1.\n\n---\n\n* * *\n\nOtro hecho [fuente: acta:A-1].");
}

#[test]
fn solo_son_titulos_las_lineas_con_almohadillas_y_un_espacio() {
    es_valida("# Título\n\n###### Sexto nivel\n\nHecho [fuente: acta:A-1].");
    // Sin espacio no es un título: es un párrafo y necesita cita.
    es_rechazada("#algo inventado");
    es_rechazada("Hecho [fuente: acta:A-1].\n\n#algo inventado");
    // Siete almohadillas tampoco son un título.
    es_rechazada("####### demasiado profundo");
}

#[test]
fn una_cita_dentro_de_un_titulo_se_valida() {
    es_valida("## Resumen [fuente: acta:A-1]");
    let error = es_rechazada("## Resumen [fuente: acta:NOEXISTE]");
    assert!(error.contains("NOEXISTE"), "{error}");
    es_rechazada("## Resumen [fuente: acta:A-1");
}

#[test]
fn los_bloques_cercados_cerrados_y_sin_cerrar_se_rechazan() {
    for texto in [
        "Hecho [fuente: acta:A-1].\n\n```rust\nlet x = 1;\n```",
        "Hecho [fuente: acta:A-1].\n\n~~~\ncódigo\n~~~",
        "Hecho [fuente: acta:A-1].\n\n```\ncódigo sin cerrar",
    ] {
        let error = es_rechazada(texto);
        assert!(error.contains("código"), "{error}");
    }
    // Las comillas invertidas simples siguen siendo texto en línea.
    es_valida("El comando `cargo test` se ejecutó [fuente: acta:A-1].");
}

#[test]
fn las_fichas_rechazan_bloques_cercados_y_solo_quitan_un_envoltorio_real() {
    let entorno = entorno("", false, true, 1000, |_, documento| {
        let ficha = ficha_valida(documento.unwrap());
        let cercada = ficha.replace("Contiene el motor", "```rust\nContiene el motor\n```");
        let envoltorio_con_cerca_interna = format!("````markdown\n{cercada}\n````");
        vec![Ok(envoltorio_con_cerca_interna), Ok(ficha)]
    });

    entorno.escriba.generar_ficha(PROYECTO).unwrap();

    let recibido = entorno.proveedor.recibido();
    assert_eq!(recibido.len(), 2);
    // Se mira el error: la instrucción de la ficha también dice «bloque de código».
    let (_, error) = recibido[1].rsplit_once("no pasó la validación").expect("falta el error");
    assert!(error.contains("bloque de código"), "{}", recibido[1]);
    assert!(!entorno.biblioteca.leer_ficha(PROYECTO).unwrap().unwrap().contains("```"));
}

#[test]
fn una_cita_con_varias_referencias_se_separa_y_cada_una_debe_ser_valida() {
    es_valida("Hecho [fuente: acta:A-1, conv:codex:s#m3].");
    es_valida("Hecho [fuente: acta:A-1; conv:codex:s#m3].");
    es_valida("Hecho [fuente: acta:A-1 ; commit:abc123 , conv:codex:s#m3].");
    let error = es_rechazada("Hecho [fuente: acta:A-1, acta:NOEXISTE].");
    assert!(error.contains("NOEXISTE"), "{error}");
    es_rechazada("Hecho [fuente: acta:NOEXISTE; acta:A-1].");
    // Una referencia válida con coma en la ruta no se parte.
    es_valida("Hecho [fuente: doc:f:/a, b/leeme.md].");
}

#[test]
fn una_cita_vacia_o_sin_cerrar_se_rechaza() {
    es_rechazada("Hecho [fuente: ].");
    es_rechazada("Hecho [fuente: acta:A-1] y más [fuente: ].");
    es_rechazada("Hecho [fuente: acta:A-1.");
    es_rechazada("Hecho [fuente: acta:A-1] y más [fuente: conv:codex:s#m3");
}

#[test]
fn deduccion_y_cita_se_pueden_combinar() {
    es_valida("Criterio propio (deducción).");
    es_valida("Hecho [fuente: acta:A-1] y criterio (deducción).");
    es_rechazada("Criterio (deducción) con cita falsa [fuente: acta:NOEXISTE].");
}

#[test]
fn r4_json_con_cercas_identicas_se_desenvuelve() {
    let entorno = entorno("", false, false, 1000, |acta, _| {
        vec![Ok(format!("```\n{}\n```", respuesta_acta(acta)))]
    });
    entorno.escriba.procesar_acta(PROYECTO, &entorno.acta.id).unwrap();
    assert_eq!(entorno.proveedor.recibido().len(), 1);
}

#[test]
fn r4_ficha_con_tildes_identicas_se_desenvuelve() {
    let entorno = entorno("", false, true, 1000, |_, documento| {
        vec![Ok(format!("~~~\n{}\n~~~", ficha_valida(documento.unwrap())))]
    });
    entorno.escriba.generar_ficha(PROYECTO).unwrap();
    let ficha = entorno.biblioteca.leer_ficha(PROYECTO).unwrap().unwrap();
    assert!(ficha.starts_with("# Qué es"));
    assert_eq!(entorno.proveedor.recibido().len(), 1);
}

#[test]
fn r7_la_verificacion_empieza_por_la_corrida_mas_reciente() {
    let mut opciones = Opciones::nuevas().con_copias(|contexto| {
        let mut copia = conversacion_base(contexto);
        copia.pruebas[0].exit_code = Some(1);
        copia.pruebas[0].extracto = "1 failed".into();
        copia.pruebas.push(ExtractoPrueba {
            comando: "pytest tests/test_b.py".into(),
            extracto: "2 passed".into(),
            n_mensaje: 9,
            exit_code: Some(0),
        });
        vec![copia]
    });
    opciones.sesion = Some("s".into());
    let entorno = entorno_con(opciones, |acta, _| vec![Ok(respuesta_acta(acta))]);
    entorno.escriba.procesar_acta(PROYECTO, &entorno.acta.id).unwrap();
    let (cambio, _) = entorno.biblioteca.leer_cambio(PROYECTO, &id_cambio(&entorno.acta)).unwrap();
    let pruebas = &cambio.verificacion.pruebas;
    assert_eq!(pruebas[0].resultado, ResultadoPrueba::Paso);
    assert!(pruebas[0].evidencia.ends_with("#m9"));
    assert_eq!(pruebas[1].resultado, ResultadoPrueba::Fallo);
    let resumen = donde_quedamos(&estado_resumen(&entorno), PROYECTO).unwrap();
    let verificacion = resumen.lines().find(|linea| linea.starts_with(&format!("- {}", cambio.id))).unwrap();
    assert!(verificacion.contains("pruebas: 1 pasó, 1 falló"), "{verificacion}");
    assert!(resumen.lines().any(|linea| linea.contains("pasó: test_b.py")), "{resumen}");
}

#[test]
fn r1_un_error_claude_sin_senal_de_disponibilidad_usa_la_espera_normal() {
    let mut entorno = entorno("", false, false, 1000, |_, _| Vec::new());
    entorno.escriba.proveedor = Arc::new(ProveedorClaudeErrorConUso("límite del proveedor"));
    let indice = &entorno.escriba.indice;
    indice.encolar(TipoTrabajo::ProcesarActa, PROYECTO, &entorno.acta.id).unwrap();

    // Margen bajo carga: la espera se cuenta desde el fallo real, así que se parte minutos en el
    // futuro y el trabajo debe estar a los dos minutos, no justo a la espera exacta de uno.
    let ahora = Utc::now() + Duracion::minutes(5);
    assert!(entorno.escriba.procesar_siguiente(ahora).unwrap());
    assert!(indice.tomar_trabajo(ahora + Duracion::seconds(30)).unwrap().is_none());
    assert!(indice.tomar_trabajo(ahora + Duracion::minutes(2)).unwrap().is_some());
    assert_eq!(indice.uso_del_dia(ahora.with_timezone(&Local).date_naive()).unwrap().tokens_entrada, 7);
}

#[test]
fn r1_un_rate_limit_error_de_claude_espera_una_hora_y_registra_el_uso() {
    let mut entorno = entorno("", false, false, 1000, |_, _| Vec::new());
    entorno.escriba.proveedor = Arc::new(ProveedorClaudeErrorConUso("rate_limit_error"));
    let indice = &entorno.escriba.indice;
    indice.encolar(TipoTrabajo::ProcesarActa, PROYECTO, &entorno.acta.id).unwrap();

    // Margen bajo carga: se parte minutos en el futuro y, tras comprobar que a los 59 minutos
    // aún no está, se le dan dos minutos extra sobre la hora exacta de disponibilidad.
    let ahora = Utc::now() + Duracion::minutes(5);
    assert!(entorno.escriba.procesar_siguiente(ahora).unwrap());
    assert!(indice.tomar_trabajo(ahora + Duracion::minutes(59)).unwrap().is_none());
    assert!(indice.tomar_trabajo(ahora + Duracion::minutes(62)).unwrap().is_some());
    assert_eq!(indice.uso_del_dia(ahora.with_timezone(&Local).date_naive()).unwrap().tokens_entrada, 7);
}

fn comprobar_espera_r9(stderr: &str, resultado_claude: Option<&str>, minutos: i64) {
    let mut entorno = entorno("", false, false, 1000, |_, _| Vec::new());
    let mut comando = format!("[Console]::Error.WriteLine('{stderr}'); ");
    if let Some(resultado) = resultado_claude {
        let respuesta = json!({
            "is_error": true,
            "result": resultado,
            "usage": {"input_tokens": 7, "output_tokens": 5},
            "total_cost_usd": 0.0025
        });
        comando.push_str(&format!("[Console]::WriteLine('{respuesta}'); "));
    }
    comando.push_str("exit 1");
    let mut proveedor = proveedor_de(
        "powershell",
        &["-NoProfile", "-Command", &comando],
        entorno.temporal.path(),
        15,
    );
    if resultado_claude.is_some() {
        proveedor.formato = FormatoSalida::ClaudeJson;
    }
    entorno.escriba.proveedor = Arc::new(proveedor);
    let indice = &entorno.escriba.indice;
    indice.encolar(TipoTrabajo::ProcesarActa, PROYECTO, &entorno.acta.id).unwrap();

    let ahora = Utc::now() + Duracion::minutes(1);
    assert!(entorno.escriba.procesar_siguiente(ahora).unwrap());
    if resultado_claude.is_some() {
        let uso = indice.uso_del_dia(ahora.with_timezone(&Local).date_naive()).unwrap();
        assert_eq!(uso, Uso {
            tokens_entrada: 7,
            tokens_salida: 5,
            costo_usd: Some(0.0025),
        });
    }
    let siguiente = ahora + Duracion::minutes(minutos);
    assert!(indice.tomar_trabajo(siguiente - Duracion::seconds(1)).unwrap().is_none(),
        "reintentó antes de {minutos} min: {stderr:?} {resultado_claude:?}");
    let trabajo = indice.tomar_trabajo(siguiente).unwrap().unwrap_or_else(|| {
        panic!("no reintentó a los {minutos} min: {stderr:?} {resultado_claude:?}")
    });
    assert_eq!(trabajo.intentos, if minutos == 60 { 0 } else { 1 });
}

#[test]
fn r9_un_marco_de_pila_no_es_un_error_http() {
    let _turno = turno_de_procesos();
    comprobar_espera_r9("at foo (cli.js:429:12)", None, 1);
}

#[test]
fn r9_el_limite_de_cinco_horas_usa_la_espera_de_disponibilidad() {
    let _turno = turno_de_procesos();
    comprobar_espera_r9("5-hour limit reached", None, 60);
}

#[test]
fn r9_un_timeout_de_solicitud_usa_la_espera_de_disponibilidad() {
    let _turno = turno_de_procesos();
    comprobar_espera_r9("Request timed out", None, 60);
}

#[test]
fn r9_claude_con_salida_no_cero_y_senal_espera_y_registra_el_uso() {
    let _turno = turno_de_procesos();
    comprobar_espera_r9("", Some("Weekly limit reached"), 60);
    comprobar_espera_r9("status: 529", Some("fallo de Claude"), 60);
}

#[test]
fn r9_claude_con_salida_no_cero_sin_senal_usa_la_espera_normal() {
    let _turno = turno_de_procesos();
    comprobar_espera_r9("DNS", Some("fallo de Claude"), 1);
}

#[test]
fn r3_la_ficha_directa_limpia_el_error_de_la_cola_y_conserva_el_uso() {
    let entorno = entorno("", false, true, 1000, |_, documento| {
        let mut respuestas = vec![Ok("ficha inválida".into()); 12];
        respuestas.push(Ok(ficha_valida(documento.unwrap())));
        respuestas
    });
    let indice = &entorno.escriba.indice;
    indice.encolar(TipoTrabajo::Ficha, PROYECTO, PROYECTO).unwrap();
    let estado = estado_resumen(&entorno);
    fallar_hasta_agotar(&entorno.escriba);
    assert_eq!(indice.trabajos_con_error(Some(PROYECTO)).unwrap().len(), 1);
    let aviso = "actualizar ficha piloto";
    assert!(donde_quedamos(&estado, PROYECTO).unwrap().contains(aviso));
    let dia = Local::now().date_naive();
    let uso_previo = indice.uso_del_dia(dia).unwrap();
    assert!(uso_previo.tokens_entrada > 0);
    let uso = entorno.escriba.generar_ficha(PROYECTO).unwrap();
    assert!(indice.trabajos_con_error(Some(PROYECTO)).unwrap().is_empty());
    assert!(!donde_quedamos(&estado, PROYECTO).unwrap().contains(aviso));
    assert_eq!(indice.uso_del_dia(dia).unwrap().tokens_entrada, uso_previo.tokens_entrada + uso.tokens_entrada);
}

fn estado_resumen(entorno: &Entorno) -> Estado {
    let raiz = entorno.biblioteca.raiz();
    let ubicacion = entorno.ubicacion.to_string_lossy().replace('\\', "/");
    fs::write(
        raiz.join(PROYECTO).join("proyecto.toml"),
        format!(
            "nombre = \"Proyecto piloto\"\nslug = \"{PROYECTO}\"\n\
             documentos_ficha = [\"docs/arquitectura.md\"]\n\
             [[ubicaciones]]\nruta = {ubicacion:?}\ntipo = \"carpeta\"\n"
        ),
    ).unwrap();
    let filtro = Arc::new(Filtro::nuevo());
    Estado {
        biblioteca: entorno.biblioteca.clone(),
        indice: Indice::abrir(&entorno.ruta_indice).unwrap(),
        filtro,
        exclusiones: Exclusiones::desde(&[], entorno.temporal.path()).unwrap(),
    }
}

// ---------------------------------------------------------------------------------------------
// Páginas de componentes al día después de cada acta
// ---------------------------------------------------------------------------------------------

/// Referencia que la página de partida ya cita: no es del acta ni de ningún cambio nuevo.
const REFERENCIA_VIEJA: &str = "conv:codex:vieja#m1";

/// Guarda la página reconstruida de `componente` con la fecha de actualización y los cambios ya
/// incorporados dados, y devuelve lo que quedó en la biblioteca.
fn guardar_pagina_componente(
    entorno: &Entorno,
    componente: &str,
    actualizada: DateTime<Utc>,
    incorporados: &[&str],
) -> (PaginaComponente, String) {
    let pagina = PaginaComponente {
        proyecto: PROYECTO.into(),
        componente: componente.into(),
        actualizada,
        origen: Origen::Reconstruido,
        fuentes: vec![REFERENCIA_VIEJA.into()],
        incorporados: incorporados.iter().map(|id| (*id).to_owned()).collect(),
    };
    let cuerpo = format!(
        "## Qué es\n\nEl componente {componente} decide los turnos [fuente: {REFERENCIA_VIEJA}].\n\n\
         ## Estado actual\n\nFunciona [fuente: {REFERENCIA_VIEJA}].\n\n\
         ## Historia\n\n- Primera versión [fuente: {REFERENCIA_VIEJA}].\n"
    );
    entorno.biblioteca.guardar_componente(&pagina, &cuerpo, "prueba").unwrap();
    entorno.biblioteca.leer_componente(PROYECTO, componente).unwrap().unwrap()
}

/// La página de `motor` puesta al día: conserva lo viejo y cita el cambio nuevo.
fn pagina_con_el_cambio(id_cambio: &str) -> String {
    format!(
        "## Qué es\n\nEl componente motor decide los turnos [fuente: {REFERENCIA_VIEJA}].\n\n\
         ## Estado actual\n\nSe actualizó el módulo [fuente: {id_cambio}].\n\n\
         ## Historia\n\n- Primera versión [fuente: {REFERENCIA_VIEJA}].\n\
         - 2026-12-05: actualización del módulo [fuente: {id_cambio}]."
    )
}

#[test]
fn cambio_de_acta_encola_actualizacion_de_componente_con_pagina() {
    let entorno = entorno("", false, false, 1000, |acta, _| {
        vec![Ok(json!({
            "titulo": "Actualización del módulo",
            "cuerpo": format!("Se actualizó el módulo [fuente: acta:{}].", acta.id),
            "componentes": ["motor", "interfaz"]
        })
        .to_string())]
    });
    // `motor` ya tiene página; `interfaz` no.
    guardar_pagina_componente(&entorno, "motor", entorno.acta.fecha - Duracion::days(4), &[]);

    entorno.escriba.procesar_acta(PROYECTO, &entorno.acta.id).unwrap();

    let indice = &entorno.escriba.indice;
    let trabajo = indice.tomar_trabajo(Utc::now()).unwrap().expect("debe quedar un trabajo");
    assert_eq!(trabajo.tipo, TipoTrabajo::ActualizarComponente);
    assert_eq!((trabajo.proyecto.as_str(), trabajo.objetivo.as_str()), (PROYECTO, "motor"));
    assert!(
        indice.tomar_trabajo(Utc::now()).unwrap().is_none(),
        "el componente sin página no se encola"
    );
}

#[test]
fn actualizar_componente_cita_el_cambio() {
    let entorno = entorno("", false, false, 1000, |acta, _| {
        vec![Ok(respuesta_acta(acta)), Ok(pagina_con_el_cambio(&id_cambio(acta)))]
    });
    let (antes, _) =
        guardar_pagina_componente(&entorno, "motor", entorno.acta.fecha - Duracion::days(4), &[]);
    entorno.escriba.procesar_acta(PROYECTO, &entorno.acta.id).unwrap();

    assert!(entorno.escriba.procesar_siguiente(Utc::now()).unwrap());

    let cambio = id_cambio(&entorno.acta);
    let recibido = entorno.proveedor.recibido();
    assert_eq!(recibido.len(), 2, "una llamada para el acta y otra para la página");
    let prompt = &recibido[1];
    assert!(prompt.contains(&cambio), "el prompt lleva el id del cambio nuevo");
    assert!(prompt.contains("El componente motor decide los turnos"), "y la página actual");
    assert!(prompt.contains("Actualización del módulo"), "y el título del cambio");
    assert!(prompt.contains("2026-12-05"), "y su fecha");

    let (pagina, cuerpo) = entorno.biblioteca.leer_componente(PROYECTO, "motor").unwrap().unwrap();
    assert!(pagina.fuentes.contains(&cambio), "la página guardada cita el cambio");
    assert!(pagina.fuentes.contains(&REFERENCIA_VIEJA.to_owned()), "y conserva lo que ya citaba");
    assert_eq!(pagina.origen, antes.origen, "el origen no cambia");
    assert!(pagina.actualizada > entorno.acta.fecha, "la página queda actualizada ahora");
    assert!(cuerpo.contains("Se actualizó el módulo"));
    let indexada = entorno.escriba.indice.obtener("COMP:piloto:motor").unwrap().unwrap();
    assert!(indexada.cuerpo.contains("Se actualizó el módulo"), "la página se reindexa");
    assert_eq!(entorno.escriba.indice.trabajos_pendientes().unwrap(), 0);
    assert!(entorno.escriba.indice.trabajos_con_error(Some(PROYECTO)).unwrap().is_empty());
}

#[test]
fn actualizar_componente_sin_cambios_nuevos_no_llama_al_modelo() {
    let entorno = entorno("", false, false, 1000, |acta, _| vec![Ok(respuesta_acta(acta))]);
    // La página ya incorporó el cambio que va a producir el acta.
    let incorporado = id_cambio(&entorno.acta);
    let antes = guardar_pagina_componente(
        &entorno,
        "motor",
        entorno.acta.fecha + Duracion::days(1),
        &[incorporado.as_str()],
    );
    entorno.escriba.procesar_acta(PROYECTO, &entorno.acta.id).unwrap();
    assert_eq!(entorno.escriba.indice.trabajos_pendientes().unwrap(), 1);

    assert!(entorno.escriba.procesar_siguiente(Utc::now()).unwrap());

    assert_eq!(entorno.proveedor.recibido().len(), 1, "solo la llamada del acta");
    assert_eq!(entorno.biblioteca.leer_componente(PROYECTO, "motor").unwrap().unwrap(), antes);
    assert_eq!(entorno.escriba.indice.trabajos_pendientes().unwrap(), 0);
    assert!(entorno.escriba.indice.trabajos_con_error(Some(PROYECTO)).unwrap().is_empty());
}

#[test]
fn actualizar_componente_sin_pagina_termina_sin_hacer_nada() {
    let entorno = entorno("", false, false, 1000, |_, _| Vec::new());
    entorno
        .escriba
        .indice
        .asegurar_trabajo(TipoTrabajo::ActualizarComponente, PROYECTO, "motor")
        .unwrap();

    assert!(entorno.escriba.procesar_siguiente(Utc::now()).unwrap());

    assert!(entorno.proveedor.recibido().is_empty());
    assert!(entorno.biblioteca.leer_componente(PROYECTO, "motor").unwrap().is_none());
    assert_eq!(entorno.escriba.indice.trabajos_pendientes().unwrap(), 0);
    assert!(entorno.escriba.indice.trabajos_con_error(Some(PROYECTO)).unwrap().is_empty());
}

/// Guarda en la biblioteca un cambio de `PROYECTO` que toca `componentes`, con la fecha dada. Su
/// cuerpo cita cada una de sus `fuentes`.
fn guardar_cambio_de_prueba(
    entorno: &Entorno,
    id: &str,
    fecha: DateTime<Utc>,
    componentes: &[&str],
    fuentes: &[&str],
) {
    let cambio = Cambio {
        id: id.into(),
        acta_id: None,
        proyecto: PROYECTO.into(),
        fecha,
        agente: Agente { herramienta: "codex".into(), modelo: None },
        titulo: format!("Título de {id}"),
        componentes: componentes.iter().map(|c| (*c).to_owned()).collect(),
        ubicacion: Ubicacion {
            carpeta: "carpeta".into(),
            rama: None,
            commit: None,
            integracion: EstadoIntegracion::SoloEnCopiaDeTrabajo,
        },
        archivos: Vec::new(),
        commits: Vec::new(),
        verificacion: Verificacion { estado: String::new(), pruebas: Vec::new() },
        pendiente: String::new(),
        origen: Origen::Acta,
        fuentes: fuentes.iter().map(|f| (*f).to_owned()).collect(),
        conversacion_no_identificada: false,
        conversacion_pudo_quedar_incompleta: false,
    };
    let cuerpo = if fuentes.is_empty() {
        "Se tocó el módulo (deducción).".to_owned()
    } else {
        fuentes
            .iter()
            .map(|fuente| format!("Se tocó el módulo [fuente: {fuente}]."))
            .collect::<Vec<_>>()
            .join("\n\n")
    };
    entorno.biblioteca.guardar_cambio(&cambio, &cuerpo, "prueba").unwrap();
}

/// Encola y corre el trabajo que pone al día la página de `componente`.
fn correr_actualizacion(entorno: &Entorno, componente: &str) {
    entorno
        .escriba
        .indice
        .asegurar_trabajo(TipoTrabajo::ActualizarComponente, PROYECTO, componente)
        .unwrap();
    assert!(entorno.escriba.procesar_siguiente(Utc::now()).unwrap());
}

#[test]
fn actualizar_componente_incorpora_un_cambio_anterior_a_la_pagina() {
    // Un acta que llegó mientras la página se actualizaba se procesa después: su cambio queda con
    // una fecha anterior a la de la página y no por eso deja de estar pendiente.
    let actualizada = Utc::now() - Duracion::hours(1);
    let entorno = entorno("", false, false, 1000, |_, _| {
        vec![Ok(pagina_con_el_cambio("C-prueba-tardio"))]
    });
    guardar_pagina_componente(&entorno, "motor", actualizada, &[]);
    guardar_cambio_de_prueba(
        &entorno,
        "C-prueba-tardio",
        actualizada - Duracion::minutes(20),
        &["motor"],
        &[],
    );

    correr_actualizacion(&entorno, "motor");

    let recibido = entorno.proveedor.recibido();
    assert_eq!(recibido.len(), 1);
    assert!(recibido[0].contains("C-prueba-tardio"), "el cambio tardío va en el prompt");
    let (pagina, _) = entorno.biblioteca.leer_componente(PROYECTO, "motor").unwrap().unwrap();
    assert_eq!(pagina.incorporados, ["C-prueba-tardio"]);
    assert!(pagina.fuentes.contains(&"C-prueba-tardio".to_owned()));

    // Con nada nuevo, otra actualización no llama al modelo ni toca la página.
    correr_actualizacion(&entorno, "motor");

    assert_eq!(entorno.proveedor.recibido().len(), 1, "no hay una segunda llamada");
    assert_eq!(
        entorno.biblioteca.leer_componente(PROYECTO, "motor").unwrap().unwrap().0,
        pagina
    );
    assert!(entorno.escriba.indice.trabajos_con_error(Some(PROYECTO)).unwrap().is_empty());
}

#[test]
fn actualizar_componente_solo_envia_los_cambios_pendientes() {
    let actualizada = Utc::now() - Duracion::hours(2);
    let entorno = entorno("", false, false, 1000, |_, _| {
        vec![Ok(pagina_con_el_cambio("C-prueba-nuevo"))]
    });
    guardar_pagina_componente(&entorno, "motor", actualizada, &["C-prueba-incorporado"]);
    // Ya incorporado a la página: no se repite.
    guardar_cambio_de_prueba(
        &entorno,
        "C-prueba-incorporado",
        actualizada - Duracion::hours(1),
        &["motor"],
        &[],
    );
    // Más viejo que la ventana de actualización: es historia, no una novedad.
    guardar_cambio_de_prueba(
        &entorno,
        "C-prueba-viejo",
        actualizada - Duracion::days(8),
        &["motor"],
        &[],
    );
    // De otro componente.
    guardar_cambio_de_prueba(
        &entorno,
        "C-prueba-otro-componente",
        actualizada + Duracion::minutes(30),
        &["interfaz"],
        &[],
    );
    // El único pendiente.
    guardar_cambio_de_prueba(
        &entorno,
        "C-prueba-nuevo",
        actualizada + Duracion::minutes(30),
        &["motor"],
        &[],
    );

    correr_actualizacion(&entorno, "motor");

    let recibido = entorno.proveedor.recibido();
    assert_eq!(recibido.len(), 1);
    assert!(recibido[0].contains("C-prueba-nuevo"));
    for excluido in ["C-prueba-incorporado", "C-prueba-viejo", "C-prueba-otro-componente"] {
        assert!(!recibido[0].contains(excluido), "{excluido} no debe ir en el prompt");
    }
    let (pagina, _) = entorno.biblioteca.leer_componente(PROYECTO, "motor").unwrap().unwrap();
    assert_eq!(pagina.incorporados, ["C-prueba-incorporado", "C-prueba-nuevo"]);
}

#[test]
fn actualizar_componente_conserva_solo_los_incorporados_dentro_de_la_ventana() {
    let ahora = Utc::now();
    let entorno = entorno("", false, false, 1000, |_, _| {
        vec![Ok(pagina_con_el_cambio("C-prueba-reciente"))]
    });
    // La página lleva diez días sin ponerse al día. De lo que ya incorporó, un cambio sigue dentro
    // de la ventana de siete días, otro quedó fuera y el tercero ya no existe.
    guardar_pagina_componente(
        &entorno,
        "motor",
        ahora - Duracion::days(10),
        &["C-prueba-fuera", "C-prueba-dentro", "C-prueba-fantasma"],
    );
    guardar_cambio_de_prueba(&entorno, "C-prueba-fuera", ahora - Duracion::days(9), &["motor"], &[]);
    guardar_cambio_de_prueba(&entorno, "C-prueba-dentro", ahora - Duracion::days(3), &["motor"], &[]);
    // Pendientes: uno ya fuera de la ventana al terminar la actualización y otro reciente.
    guardar_cambio_de_prueba(&entorno, "C-prueba-de-ocho-dias", ahora - Duracion::days(8), &["motor"], &[]);
    guardar_cambio_de_prueba(&entorno, "C-prueba-reciente", ahora - Duracion::hours(2), &["motor"], &[]);

    correr_actualizacion(&entorno, "motor");

    let recibido = entorno.proveedor.recibido();
    assert!(recibido[0].contains("C-prueba-de-ocho-dias") && recibido[0].contains("C-prueba-reciente"));
    let (pagina, _) = entorno.biblioteca.leer_componente(PROYECTO, "motor").unwrap().unwrap();
    assert_eq!(pagina.incorporados, ["C-prueba-dentro", "C-prueba-reciente"]);
    assert!(pagina.actualizada >= ahora, "la página queda actualizada al corte de esta pasada");
}

#[test]
fn actualizar_componente_acepta_las_fuentes_del_propio_cambio() {
    let actualizada = Utc::now() - Duracion::hours(1);
    let propia = "conv:codex:propia#m2";
    let respuesta = format!(
        "## Qué es\n\nEl componente motor decide los turnos [fuente: {REFERENCIA_VIEJA}].\n\n\
         ## Estado actual\n\nSe usó la conversación [fuente: {propia}].\n\n\
         ## Historia\n\n- Primera versión [fuente: {REFERENCIA_VIEJA}].\n\
         - Cambio reciente [fuente: C-prueba-propio]."
    );
    let entorno = entorno("", false, false, 1000, |_, _| vec![Ok(respuesta)]);
    guardar_pagina_componente(&entorno, "motor", actualizada, &[]);
    // El cuerpo del cambio cita `propia`: es una referencia que el modelo ve en el prompt.
    guardar_cambio_de_prueba(
        &entorno,
        "C-prueba-propio",
        actualizada + Duracion::minutes(10),
        &["motor"],
        &[propia],
    );

    correr_actualizacion(&entorno, "motor");

    let recibido = entorno.proveedor.recibido();
    assert_eq!(recibido.len(), 1, "la respuesta pasa la validación al primer intento");
    assert!(recibido[0].contains(propia), "el cuerpo del cambio va en el prompt");
    let (pagina, _) = entorno.biblioteca.leer_componente(PROYECTO, "motor").unwrap().unwrap();
    assert!(pagina.fuentes.contains(&propia.to_owned()));
    assert!(entorno.escriba.indice.trabajos_con_error(Some(PROYECTO)).unwrap().is_empty());
}

#[test]
fn diff_y_documentos_ficha_respetan_exclusiones_del_proyecto() {
    let mut opciones = Opciones::nuevas();
    opciones.git = true;
    opciones.archivos_declarados = vec!["apps/panel-pc/a.py".into(), "privado/secreto.txt".into()];
    opciones.archivos_git = vec!["apps/panel-pc/a.py".into(), "privado/secreto.txt".into()];
    let mut entorno = entorno_con(opciones, |acta, _| {
        vec![
            Ok(respuesta_acta(acta)),
            Ok(ficha_valida(&format!("doc:{}/visible.md", normalizar(&acta.ubicacion.carpeta)))),
        ]
    });
    entorno.escriba.proyectos[0].exclusiones = vec!["privado/**".into()];
    let privado = entorno.ubicacion.join("privado/secreto.txt");
    fs::create_dir_all(privado.parent().unwrap()).unwrap();
    fs::write(&privado, "CANARIO_DIFF_EXCLUIDO_PROYECTO\n").unwrap();
    git(&entorno.ubicacion, &["add", "privado/secreto.txt"]);
    git(&entorno.ubicacion, &["commit", "-m", "privado"]);
    fs::write(&privado, "CANARIO_DIFF_EXCLUIDO_PROYECTO_MODIFICADO\n").unwrap();
    fs::write(entorno.ubicacion.join("apps/panel-pc/a.py"), "cambio visible\n").unwrap();

    entorno.escriba.procesar_acta(PROYECTO, &entorno.acta.id).unwrap();
    let enviado_acta = &entorno.proveedor.recibido()[0];
    assert!(enviado_acta.contains("cambio visible"), "{enviado_acta}");
    assert!(!enviado_acta.contains("CANARIO_DIFF_EXCLUIDO_PROYECTO"), "{enviado_acta}");

    // También en `documentos_ficha`: un archivo en `privado/**` indexado antes no entra en el prompt.
    let ruta_privada = entorno.ubicacion.join("privado/doc.md");
    let ruta_visible = entorno.ubicacion.join("visible.md");
    entorno.escriba.indice.indexar(&DocIndexado {
        id: format!("doc:{}", normalizar(&ruta_privada.to_string_lossy())),
        proyecto: PROYECTO.into(),
        tipo: TipoDoc::DocProyecto,
        titulo: "Privado".into(),
        cuerpo: "CANARIO_FICHA_EXCLUIDO_PROYECTO".into(),
        ruta: "privado/doc.md".into(),
        fecha: "2026-12-05T12:00:00Z".into(),
        agente: None,
    }).unwrap();
    entorno.escriba.indice.indexar(&DocIndexado {
        id: format!("doc:{}", normalizar(&ruta_visible.to_string_lossy())),
        proyecto: PROYECTO.into(),
        tipo: TipoDoc::DocProyecto,
        titulo: "Visible".into(),
        cuerpo: "Documento público del proyecto.".into(),
        ruta: "visible.md".into(),
        fecha: "2026-12-05T12:00:00Z".into(),
        agente: None,
    }).unwrap();
    entorno.escriba.proyectos[0].documentos_ficha = vec!["privado/doc.md".into(), "visible.md".into()];

    entorno.escriba.generar_ficha(PROYECTO).unwrap();
    let enviado_ficha = &entorno.proveedor.recibido()[1];
    assert!(enviado_ficha.contains("Documento público del proyecto"), "{enviado_ficha}");
    assert!(!enviado_ficha.contains("CANARIO_FICHA_EXCLUIDO_PROYECTO"), "{enviado_ficha}");
}

#[test]
fn tope_diario_en_correccion_difiere_sin_gastar_intentos_ni_marcar_error() {
    let entorno = entorno("", false, false, 15, |acta, _| {
        vec![Ok(respuesta_citando(acta, "conv:codex:NOEXISTE#m1")), Ok(respuesta_acta(acta))]
    });
    entorno.escriba.indice.encolar(TipoTrabajo::ProcesarActa, PROYECTO, &entorno.acta.id).unwrap();

    assert!(entorno.escriba.procesar_siguiente(Utc::now()).unwrap());

    let conexion = rusqlite::Connection::open(&entorno.ruta_indice).unwrap();
    let (estado, intentos): (String, i64) = conexion
        .query_row(
            "SELECT estado, intentos FROM trabajos WHERE objetivo = ?1",
            [&entorno.acta.id],
            |fila| Ok((fila.get(0)?, fila.get(1)?)),
        )
        .unwrap();
    assert_eq!(estado, "pendiente");
    assert_eq!(intentos, 0, "el tope diario no debe consumir intentos de fallo");
    assert!(entorno.escriba.indice.trabajos_con_error(None).unwrap().is_empty());
}

#[test]
fn acta_con_sesion_aun_no_copiada_espera_antes_de_procesar() {
    let mut opciones = Opciones::nuevas();
    opciones.sesion = Some("sesion-nueva".into());
    let entorno = entorno_con(opciones, |acta, _| vec![Ok(respuesta_acta(acta))]);
    entorno.escriba.indice.encolar(TipoTrabajo::ProcesarActa, PROYECTO, &entorno.acta.id).unwrap();
    let ahora = Utc::now();

    // Primer turno: la sesión aún no fue copiada por el vigilante, así que el escriba espera.
    assert!(entorno.escriba.procesar_siguiente(ahora).unwrap());
    assert!(entorno.proveedor.recibido().is_empty());
    assert_eq!(entorno.escriba.indice.trabajos_pendientes().unwrap(), 1);

    // El vigilante copia la sesión; en el siguiente turno ya se adjunta y se procesa.
    let mut copia = Conversacion {
        herramienta: "codex".into(),
        sesion: "sesion-nueva".into(),
        cwd: entorno.ubicacion.to_string_lossy().into_owned(),
        rama: None,
        modelo: None,
        inicio: entorno.acta.fecha - Duracion::minutes(1),
        fin: entorno.acta.fecha + Duracion::seconds(5),
        mensajes: vec![Mensaje {
            n: 1,
            rol: Rol::Usuario,
            fecha: entorno.acta.fecha,
            texto: "Prueba de sesión recién copiada".into(),
        }],
        ediciones: Vec::new(),
        pruebas: Vec::new(),
        tokens: None,
        reconocidos: Default::default(),
        no_reconocidos: Default::default(),
    };
    copia.ediciones.push(Edicion { ruta: "apps/panel-pc/nuevo.py".into(), n_mensaje: 1 });
    guardar_copia(&copia, PROYECTO, &Filtro::nuevo(), &entorno.dir_copias).unwrap();

    assert!(entorno.escriba.procesar_siguiente(ahora + Duracion::minutes(2)).unwrap());
    assert_eq!(entorno.proveedor.recibido().len(), 1);
    assert!(entorno.proveedor.recibido()[0].contains("conv:codex:sesion-nueva#m1"));
}

#[test]
fn actualizar_componente_ignora_cambios_reconstruidos_y_reencola_tras_error() {
    let actualizada = Utc::now() - Duracion::hours(1);
    let entorno = entorno("", false, false, 1000, |acta, _| vec![Ok(respuesta_acta(acta))]);
    guardar_pagina_componente(&entorno, "motor", actualizada, &[]);
    // Un cambio `Origen::Reconstruido` reciente no debe volver a disparar actualización.
    let reconstruido = Cambio {
        id: "C-reconstruido-reciente".into(),
        acta_id: None,
        proyecto: PROYECTO.into(),
        fecha: actualizada + Duracion::minutes(5),
        agente: Agente { herramienta: "codex".into(), modelo: None },
        titulo: "Cambio reconstruido".into(),
        componentes: vec!["motor".into()],
        ubicacion: Ubicacion {
            carpeta: "carpeta".into(),
            rama: None,
            commit: None,
            integracion: EstadoIntegracion::EnRama,
        },
        archivos: Vec::new(),
        commits: Vec::new(),
        verificacion: Verificacion { estado: String::new(), pruebas: Vec::new() },
        pendiente: String::new(),
        origen: Origen::Reconstruido,
        fuentes: vec![REFERENCIA_VIEJA.into()],
        conversacion_no_identificada: false,
        conversacion_pudo_quedar_incompleta: false,
    };
    entorno.biblioteca.guardar_cambio(&reconstruido, "Reconstruido [fuente: conv:codex:vieja#m1].", "prueba").unwrap();
    correr_actualizacion(&entorno, "motor");
    assert!(entorno.proveedor.recibido().is_empty(), "un cambio reconstruido no debe reenviarse");

    // Un trabajo anterior en estado `error` no debe impedir que un acta nueva encole otra actualización.
    let fallido = entorno.escriba.indice.encolar(TipoTrabajo::ActualizarComponente, PROYECTO, "motor").unwrap();
    entorno.escriba.indice.tomar_trabajo(Utc::now()).unwrap().unwrap();
    entorno.escriba.indice.fallar_trabajo(fallido, "fallo anterior", None).unwrap();
    entorno.escriba.procesar_acta(PROYECTO, &entorno.acta.id).unwrap();
    assert_eq!(entorno.escriba.indice.trabajos_pendientes().unwrap(), 1);
}

#[test]
fn timeout_del_proveedor_no_es_error_de_disponibilidad() {
    let _turno = turno_de_procesos();
    let mut entorno = entorno("", false, false, 1000, |_, _| Vec::new());
    entorno.escriba.proveedor = Arc::new(proveedor_de(
        "powershell",
        &["-NoProfile", "-Command", "Start-Sleep 30"],
        entorno.temporal.path(),
        1,
    ));
    entorno
        .escriba
        .indice
        .encolar(TipoTrabajo::ProcesarActa, PROYECTO, &entorno.acta.id)
        .unwrap();

    assert!(entorno.escriba.procesar_siguiente(Utc::now()).unwrap());

    let conexion = rusqlite::Connection::open(&entorno.ruta_indice).unwrap();
    let (estado, intentos, esperas_disponibilidad): (String, i64, i64) = conexion
        .query_row(
            "SELECT estado, intentos, esperas_disponibilidad FROM trabajos WHERE objetivo = ?1",
            [&entorno.acta.id],
            |fila| Ok((fila.get(0)?, fila.get(1)?, fila.get(2)?)),
        )
        .unwrap();
    assert_eq!(estado, "pendiente");
    assert_eq!(intentos, 1, "un timeout debe consumir intento de fallo, no esperar disponibilidad");
    assert_eq!(esperas_disponibilidad, 0);
}

#[test]
fn borrar_llamadas_huerfanas_conserva_las_de_un_proceso_vivo() {
    let temporal = TempDir::new().unwrap();
    let viva = temporal.path().join(format!("llamada-{}-0", std::process::id()));
    let muerta = temporal.path().join("llamada-7-0");
    fs::create_dir_all(&viva).unwrap();
    fs::create_dir_all(&muerta).unwrap();
    let proveedor = proveedor_de("cmd", &[], temporal.path(), 5);

    let borradas = proveedor.borrar_llamadas_huerfanas().unwrap();

    assert_eq!(borradas, 1);
    assert!(viva.is_dir(), "la carpeta de un proceso vivo no debe borrarse");
    assert!(!muerta.exists(), "la carpeta de un proceso muerto debe borrarse");
}

#[test]
fn clasifica_salidas_node_dotnet_pester_y_go() {
    for (texto, esperado) in [
        ("# pass 4\n# fail 0", ResultadoPrueba::Paso),
        ("# pass 3\n# fail 1", ResultadoPrueba::Fallo),
        ("Passed!  - Failed:     0, Passed:    12", ResultadoPrueba::Paso),
        ("Failed!  - Failed:     2, Passed:    10", ResultadoPrueba::Fallo),
        ("Tests completed in 0.2s\nPassed: 5, Failed: 0", ResultadoPrueba::Paso),
        ("ok  \texample.com/pkg\t0.123s", ResultadoPrueba::Paso),
        ("--- FAIL: TestAlgo (0.00s)\nFAIL\texample.com/pkg", ResultadoPrueba::Fallo),
    ] {
        let extracto = ExtractoPrueba {
            comando: "test".into(),
            extracto: texto.into(),
            n_mensaje: 1,
            exit_code: None,
        };
        assert_eq!(clasificar_prueba(&extracto), esperado, "{texto}");
    }
}

#[test]
fn procesar_acta_acota_mensajes_ediciones_y_pruebas_al_punto_del_acta() {
    let t0 = Utc::now() - Duracion::minutes(20);
    let mut opciones = Opciones::nuevas();
    opciones.sesion = Some("sesion-acotada".into());
    let opciones = opciones.con_copias(move |contexto| {
        vec![Conversacion {
            herramienta: "codex".into(),
            sesion: "sesion-acotada".into(),
            cwd: contexto.ubicacion.clone(),
            rama: Some("main".into()),
            modelo: Some("gpt-5".into()),
            inicio: t0,
            fin: t0 + Duracion::minutes(18),
            mensajes: vec![
                Mensaje { n: 1, rol: Rol::Usuario, fecha: t0 + Duracion::minutes(1), texto: "PARTE-UNO inicio".into() },
                Mensaje { n: 2, rol: Rol::Asistente, fecha: t0 + Duracion::minutes(3), texto: "PARTE-UNO fin".into() },
                Mensaje { n: 3, rol: Rol::Usuario, fecha: t0 + Duracion::minutes(8), texto: "PARTE-DOS inicio".into() },
                Mensaje { n: 4, rol: Rol::Asistente, fecha: t0 + Duracion::minutes(10), texto: "PARTE-DOS fin".into() },
                Mensaje { n: 5, rol: Rol::Asistente, fecha: t0 + Duracion::minutes(16), texto: "POST-ACTA futuro".into() },
            ],
            ediciones: vec![
                Edicion { ruta: "src/uno.rs".into(), n_mensaje: 2 },
                Edicion { ruta: "src/dos.rs".into(), n_mensaje: 4 },
                Edicion { ruta: "src/futuro.rs".into(), n_mensaje: 5 },
            ],
            pruebas: vec![
                ExtractoPrueba { comando: "cargo test --test uno".into(), extracto: "1 passed".into(), n_mensaje: 2, exit_code: Some(0) },
                ExtractoPrueba { comando: "cargo test --test dos".into(), extracto: "1 passed".into(), n_mensaje: 4, exit_code: Some(0) },
                ExtractoPrueba { comando: "cargo test --test futuro".into(), extracto: "1 passed".into(), n_mensaje: 5, exit_code: Some(0) },
            ],
            tokens: None,
            reconocidos: Default::default(),
            no_reconocidos: Default::default(),
        }]
    });
    let entorno = entorno_con(opciones, |_, _| {
        vec![
            Ok(json!({
                "titulo": "Segunda parte",
                "cuerpo": "Se hizo la segunda parte [fuente: conv:codex:sesion-acotada#m4].",
                "componentes": []
            })
            .to_string()),
        ]
    });
    let acta_1 = Acta {
        id: "A-20261205-120001-a001".into(),
        fecha: t0 + Duracion::minutes(5),
        que_hice: "Primera parte".into(),
        ..entorno.acta.clone()
    };
    let acta_2 = Acta {
        id: "A-20261205-120002-a002".into(),
        fecha: t0 + Duracion::minutes(12),
        que_hice: "Segunda parte".into(),
        ..entorno.acta.clone()
    };
    entorno.biblioteca.guardar_acta(acta_1).unwrap();
    let acta_2 = entorno.biblioteca.guardar_acta(acta_2).unwrap();

    entorno.escriba.procesar_acta(PROYECTO, &acta_2.id).unwrap();

    let prompts = entorno.proveedor.recibido();
    assert_eq!(prompts.len(), 1);
    let material = &prompts[0];
    assert!(material.contains("PARTE-DOS inicio") && material.contains("PARTE-DOS fin"));
    assert!(!material.contains("PARTE-UNO"));
    assert!(!material.contains("POST-ACTA futuro"));

    let (cambio, _) = entorno
        .biblioteca
        .leer_cambio(PROYECTO, &alejandria::modelo::id_cambio_de_acta(&acta_2.id))
        .unwrap();
    assert_eq!(cambio.verificacion.pruebas.len(), 1);
    assert_eq!(cambio.verificacion.pruebas[0].que, "cargo test --test dos");
    assert!(cambio.archivos.iter().any(|a| a.ruta == "src/dos.rs"));
    assert!(!cambio.archivos.iter().any(|a| a.ruta == "src/uno.rs" || a.ruta == "src/futuro.rs"));
}

struct VariableTemporal(&'static str);

impl VariableTemporal {
    fn definir(nombre: &'static str, valor: &str) -> Self {
        unsafe {
            std::env::set_var(nombre, valor);
        }
        Self(nombre)
    }
}

impl Drop for VariableTemporal {
    fn drop(&mut self) {
        unsafe {
            std::env::remove_var(self.0);
        }
    }
}

#[test]
fn config_perfiles_legado_y_multiperfil_validacion() {
    let temporal = TempDir::new().unwrap();
    let base = r#"
        [servidor]
        direccion = "127.0.0.1:8090"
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
    "#;

    let ruta_legado = temporal.path().join("legado.toml");
    fs::write(
        &ruta_legado,
        format!(
            "{base}\n[escriba]\nprograma = \"claude\"\nargumentos = [\"-p\", \"--model\", \"haiku\"]\nformato = \"claude_json\"\n"
        ),
    )
    .unwrap();
    let cfg_legado = Config::cargar(&ruta_legado).unwrap();
    let (activo, perfiles) = cfg_legado.escriba.as_ref().unwrap().perfiles_efectivos().unwrap();
    assert_eq!(activo, "predeterminado");
    assert_eq!(perfiles.len(), 1);

    let ruta_multi = temporal.path().join("multi.toml");
    fs::write(
        &ruta_multi,
        format!(
            "{base}
            [escriba]
            perfil_activo = \"ollama\"
            [escriba.perfiles.openai_api]
            tipo = \"openai\"
            modelo = \"gpt-4o-mini\"
            [escriba.perfiles.ollama]
            tipo = \"openai\"
            modelo = \"qwen2.5-coder:7b\"
            url_base = \"http://127.0.0.1:11434/v1\"
            [escriba.perfiles.gemini]
            tipo = \"gemini\"
            modelo = \"gemini-2.5-flash\"
            "
        ),
    )
    .unwrap();
    let cfg_multi = Config::cargar(&ruta_multi).unwrap();
    let (activo_multi, perfiles_multi) =
        cfg_multi.escriba.as_ref().unwrap().perfiles_efectivos().unwrap();
    assert_eq!(activo_multi, "ollama");
    assert_eq!(perfiles_multi.len(), 3);

    let ruta_invalida = temporal.path().join("invalida.toml");
    fs::write(
        &ruta_invalida,
        format!(
            "{base}
            [escriba]
            perfil_activo = \"no-existe\"
            [escriba.perfiles.uno]
            tipo = \"openai\"
            modelo = \"gpt-4o-mini\"
            "
        ),
    )
    .unwrap();
    assert!(Config::cargar(&ruta_invalida).is_err());

    let ruta_url_mala = temporal.path().join("url_mala.toml");
    fs::write(
        &ruta_url_mala,
        format!(
            "{base}
            [escriba.perfiles.uno]
            tipo = \"openai\"
            modelo = \"gpt-4o-mini\"
            url_base = \"ftp://127.0.0.1:11434\"
            "
        ),
    )
    .unwrap();
    assert!(Config::cargar(&ruta_url_mala).is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn proveedor_http_openai_ollama_anthropic_gemini_y_filtrado() {
    use axum::Router;
    use axum::extract::Json;
    use axum::http::{HeaderMap, Uri};
    use axum::routing::post;

    #[derive(Default)]
    struct Captura {
        auth_openai: Vec<Option<String>>,
        cuerpos_openai: Vec<Value>,
        header_anthropic: Option<String>,
        query_gemini: Option<String>,
        header_gemini: Option<String>,
    }

    let captura = Arc::new(Mutex::new(Captura::default()));
    let c_openai = Arc::clone(&captura);
    let c_anthropic = Arc::clone(&captura);
    let c_gemini = Arc::clone(&captura);

    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let cap = Arc::clone(&c_openai);
                async move {
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    let mut guard = cap.lock().unwrap();
                    guard.auth_openai.push(auth);
                    guard.cuerpos_openai.push(body);
                    Json(json!({
                        "choices": [{"message": {"content": "respuesta openai"}}],
                        "usage": {"prompt_tokens": 11, "completion_tokens": 7}
                    }))
                }
            }),
        )
        .route(
            "/v1/messages",
            post(move |headers: HeaderMap, Json(_body): Json<Value>| {
                let cap = Arc::clone(&c_anthropic);
                async move {
                    cap.lock().unwrap().header_anthropic = headers
                        .get("x-api-key")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    Json(json!({
                        "content": [
                            {"type": "thinking", "thinking": "ignorar"},
                            {"type": "text", "text": "parte uno "},
                            {"type": "text", "text": "parte dos"}
                        ],
                        "usage": {
                            "input_tokens": 10,
                            "cache_creation_input_tokens": 2,
                            "cache_read_input_tokens": 3,
                            "output_tokens": 9
                        }
                    }))
                }
            }),
        )
        .route(
            "/v1beta/models/{modelo}",
            post(move |headers: HeaderMap, uri: Uri, Json(_body): Json<Value>| {
                let cap = Arc::clone(&c_gemini);
                async move {
                    let mut guard = cap.lock().unwrap();
                    guard.query_gemini = uri.query().map(str::to_owned);
                    guard.header_gemini = headers
                        .get("x-goog-api-key")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    Json(json!({
                        "candidates": [{
                            "content": {
                                "parts": [
                                    {"text": "pensamiento interno", "thought": true},
                                    {"text": "respuesta gemini"}
                                ]
                            }
                        }],
                        "usageMetadata": {
                            "promptTokenCount": 14,
                            "candidatesTokenCount": 6,
                            "thoughtsTokenCount": 4
                        }
                    }))
                }
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dir = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let _g_openai =
        VariableTemporal::definir("ALEJANDRIA_PRUEBA_OPENAI_KEY_1", "clave-openai-demo");
    let _g_anthropic =
        VariableTemporal::definir("ALEJANDRIA_PRUEBA_ANTHROPIC_KEY_1", "clave-anthropic-demo");
    let _g_gemini =
        VariableTemporal::definir("ALEJANDRIA_PRUEBA_GEMINI_KEY_1", "clave-gemini-demo");

    // OpenAI con clave + filtrado previo de secretos (desde contexto #[tokio::test]).
    let openai = ProveedorHttp::desde_openai(
        "gpt-4o-mini".into(),
        Some(format!("http://{dir}/v1")),
        Some("ALEJANDRIA_PRUEBA_OPENAI_KEY_1".into()),
        10,
        None,
    );
    assert_eq!(openai.nombre(), "openai:gpt-4o-mini");
    let resp = openai
        .completar("Usa sk-CANARIOabcdefghijklmnopqrstuvwxyz0123456789")
        .unwrap();
    assert_eq!(resp.texto, "respuesta openai");
    assert_eq!(resp.uso.tokens_entrada, 11);
    assert_eq!(resp.uso.tokens_salida, 7);

    // Ollama local (OpenAI sin API key).
    let ollama = ProveedorHttp::desde_openai(
        "qwen2.5-coder:7b".into(),
        Some(format!("http://{dir}/v1")),
        None,
        10,
        None,
    );
    assert_eq!(ollama.completar("hola").unwrap().texto, "respuesta openai");

    // Anthropic.
    let anthropic = ProveedorHttp::desde_anthropic(
        "claude-haiku-4-5".into(),
        Some(format!("http://{dir}")),
        Some("ALEJANDRIA_PRUEBA_ANTHROPIC_KEY_1".into()),
        10,
        None,
    );
    let resp_a = anthropic.completar("hola").unwrap();
    assert_eq!(resp_a.texto, "parte uno parte dos");
    assert_eq!(resp_a.uso.tokens_entrada, 15);
    assert_eq!(resp_a.uso.tokens_salida, 9);

    // Gemini.
    let gemini = ProveedorHttp::desde_gemini(
        "gemini-2.5-flash".into(),
        Some(format!("http://{dir}")),
        Some("ALEJANDRIA_PRUEBA_GEMINI_KEY_1".into()),
        10,
        None,
    );
    let resp_g = gemini.completar("hola").unwrap();
    assert_eq!(resp_g.texto, "respuesta gemini");
    assert_eq!(resp_g.uso.tokens_entrada, 14);
    assert_eq!(resp_g.uso.tokens_salida, 10);

    // Variable de entorno ausente falla sin filtrar secretos.
    let ausente = ProveedorHttp::desde_openai(
        "gpt-4o-mini".into(),
        Some(format!("http://{dir}/v1")),
        Some("ALEJANDRIA_VARIABLE_AUSENTE_XYZ".into()),
        10,
        None,
    );
    let err = ausente.completar("hola").unwrap_err().to_string();
    assert!(err.contains("ALEJANDRIA_VARIABLE_AUSENTE_XYZ"), "{err}");

    let guard = captura.lock().unwrap();
    assert_eq!(
        guard.auth_openai,
        vec![Some("Bearer clave-openai-demo".into()), None]
    );
    let prompt_enviado = guard.cuerpos_openai[0]["messages"][0]["content"]
        .as_str()
        .unwrap();
    assert!(!prompt_enviado.contains("sk-CANARIO"), "{prompt_enviado}");
    assert!(prompt_enviado.contains("[secreto eliminado"), "{prompt_enviado}");
    assert_eq!(guard.header_anthropic.as_deref(), Some("clave-anthropic-demo"));
    assert_eq!(guard.header_gemini.as_deref(), Some("clave-gemini-demo"));
    assert!(guard.query_gemini.is_none());
}

#[test]
fn selector_cambia_en_caliente_y_persiste_perfil_activo() {
    let temporal = TempDir::new().unwrap();
    let ruta_config = temporal.path().join("alejandria.toml");
    fs::write(
        &ruta_config,
        r#"
        [servidor]
        direccion = "127.0.0.1:8090"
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
        [escriba]
        perfil_activo = "alpha"
        [escriba.perfiles.alpha]
        tipo = "openai"
        etiqueta = "Alpha"
        modelo = "gpt-4o-mini"
        url_base = "http://127.0.0.1:11434/v1"
        [escriba.perfiles.beta]
        tipo = "gemini"
        etiqueta = "Beta"
        modelo = "gemini-2.5-flash"
        "#,
    )
    .unwrap();
    let config = Config::cargar(&ruta_config).unwrap();

    let selector = SelectorProveedor::desde_config(&config, temporal.path(), temporal.path()).unwrap();
    assert!(selector.esta_configurado());
    assert_eq!(selector.perfil_activo().as_deref(), Some("alpha"));
    assert_eq!(selector.nombre(), "openai:gpt-4o-mini");

    selector.seleccionar("beta").unwrap();
    assert_eq!(selector.perfil_activo().as_deref(), Some("beta"));
    assert_eq!(selector.nombre(), "gemini:gemini-2.5-flash");
    assert!(selector.seleccionar("inexistente").is_err());

    // Al reiniciar desde la misma carpeta de datos, recupera el perfil guardado.
    let recargado =
        SelectorProveedor::desde_config(&config, temporal.path(), temporal.path()).unwrap();
    assert_eq!(recargado.perfil_activo().as_deref(), Some("beta"));
    assert_eq!(recargado.nombre(), "gemini:gemini-2.5-flash");

    // Si el archivo guardado apunta a un perfil borrado, cae al perfil configurado sin fallar.
    fs::write(
        temporal.path().join("datos/escriba/perfil_activo.txt"),
        "eliminado",
    )
    .unwrap();
    let respaldo =
        SelectorProveedor::desde_config(&config, temporal.path(), temporal.path()).unwrap();
    assert_eq!(respaldo.perfil_activo().as_deref(), Some("alpha"));
}

#[test]
fn idioma_en_envia_instrucciones_en_ingles_y_notario_valida_fuentes_y_secciones() {
    let mut opciones = Opciones::nuevas();
    opciones.con_ficha = true;
    let mut entorno = entorno_con(opciones, |acta, doc_ficha| {
        let ref_ficha = doc_ficha.expect("debe haber documento de ficha");
        vec![
            Ok(json!({
                "titulo": "Module updated",
                "cuerpo": format!(
                    "Updated module behavior [source: acta:{}].\n\nFollow-up note (inference).",
                    acta.id
                ),
                "componentes": ["motor"]
            })
            .to_string()),
            Ok(format!(
                "## What it is\n\nProject summary [source: {ref_ficha}].\n\n\
                 ## Components\n\nCore module (inference).\n\n\
                 ## Current state and key rules\n\nActive development [source: {ref_ficha}]."
            )),
        ]
    });
    entorno.escriba.idioma = Idioma::En;

    entorno.escriba.procesar_acta(PROYECTO, &entorno.acta.id).unwrap();
    entorno.escriba.generar_ficha(PROYECTO).unwrap();

    let prompts = entorno.proveedor.recibido();
    assert_eq!(prompts.len(), 2);
    assert!(prompts[0].contains("Write the change entry text in English"), "{}", prompts[0]);
    assert!(prompts[1].contains("Write a concise project card in English Markdown"), "{}", prompts[1]);

    let (cambio, cuerpo_cambio) = entorno
        .biblioteca
        .leer_cambio(PROYECTO, &alejandria::modelo::id_cambio_de_acta(&entorno.acta.id))
        .unwrap();
    assert_eq!(cambio.titulo, "Module updated");
    assert!(cuerpo_cambio.contains("[source: acta:"));

    let ficha = entorno.biblioteca.leer_ficha(PROYECTO).unwrap().unwrap();
    assert!(ficha.contains("## Current state and key rules"));

    let mut refs = HashSet::new();
    refs.insert("C-1".to_owned());
    let pagina = "## What it is\n\nEngine core [source: C-1].\n\n\
                  ## Current state\n\nStable (inference).\n\n\
                  ## History\n\nAdded tests [source: C-1].";
    assert!(alejandria::reconstruccion::validar_pagina_componente(pagina, &refs).is_ok());
}

#[test]
fn precios_http_calculan_costo_y_config_rechaza_negativos_y_selector_prueba_perfil() {
    use axum::Router;
    use axum::http::StatusCode;
    use axum::routing::post;

    let temporal = TempDir::new().unwrap();
    let base = r#"
        [servidor]
        direccion = "127.0.0.1:8090"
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
    "#;
    let ruta_mala = temporal.path().join("precio_negativo.toml");
    fs::write(
        &ruta_mala,
        format!(
            "{base}\n[escriba.perfiles.uno]\ntipo = \"openai\"\nmodelo = \"gpt-4o-mini\"\nprecio_entrada_1m = -0.5\n"
        ),
    )
    .unwrap();
    assert!(Config::cargar(&ruta_mala).is_err());

    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let dir = listener.local_addr().unwrap();
            tx.send(dir).unwrap();
            let app = Router::new()
                .route(
                    "/ok/v1/chat/completions",
                    post(|| async {
                        axum::Json(json!({
                            "choices": [{"message": {"content": "OK listo"}}],
                            "usage": {"prompt_tokens": 1_000_000, "completion_tokens": 500_000}
                        }))
                    }),
                )
                .route(
                    "/fail/v1/chat/completions",
                    post(|| async {
                        (
                            StatusCode::BAD_REQUEST,
                            r#"{"error":{"message":"fallo con sk-CANARIOabcdefghijklmnopqrstuvwxyz0123456789"}}"#,
                        )
                    }),
                );
            let _ = axum::serve(listener, app).await;
        });
    });
    let dir = rx.recv().unwrap();

    let proveedor = ProveedorHttp::desde_openai(
        "gpt-4o-mini".into(),
        Some(format!("http://{dir}/ok/v1")),
        None,
        10,
        None,
    )
    .con_precios(Some(0.20), Some(0.80));
    let resp = proveedor.completar("hola").unwrap();
    let costo = resp.uso.costo_usd.expect("debe calcular costo");
    assert!((costo - 0.60).abs() < 1e-9, "costo={costo}");

    let ruta_sel = temporal.path().join("sel.toml");
    fs::write(
        &ruta_sel,
        format!(
            "{base}\n\
            [escriba]\n\
            perfil_activo = \"ok\"\n\
            [escriba.perfiles.ok]\n\
            tipo = \"openai\"\n\
            modelo = \"gpt-4o-mini\"\n\
            url_base = \"http://{dir}/ok/v1\"\n\
            [escriba.perfiles.fail]\n\
            tipo = \"openai\"\n\
            modelo = \"gpt-4o-mini\"\n\
            url_base = \"http://{dir}/fail/v1\"\n"
        ),
    )
    .unwrap();
    let cfg = Config::cargar(&ruta_sel).unwrap();
    let selector = SelectorProveedor::desde_config(&cfg, temporal.path(), temporal.path()).unwrap();

    let prueba_ok = selector.probar_perfil("ok").unwrap();
    assert!(prueba_ok.ok);
    assert_eq!(prueba_ok.tokens_entrada, 1_000_000);
    assert_eq!(prueba_ok.tokens_salida, 500_000);
    assert_eq!(prueba_ok.detalle, "OK listo");

    let prueba_fail = selector.probar_perfil("fail").unwrap();
    assert!(!prueba_fail.ok);
    assert!(!prueba_fail.detalle.contains("sk-CANARIO"), "{}", prueba_fail.detalle);
    assert!(prueba_fail.detalle.contains("[secreto eliminado"), "{}", prueba_fail.detalle);
}

#[test]
fn selector_cambia_idioma_escriba_en_caliente_y_persiste() {
    let temporal = TempDir::new().unwrap();
    let ruta_config = temporal.path().join("alejandria.toml");
    fs::write(
        &ruta_config,
        r#"
        idioma = "es"
        [servidor]
        direccion = "127.0.0.1:8090"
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
        [escriba.perfiles.alpha]
        tipo = "openai"
        modelo = "gpt-4o-mini"
        url_base = "http://127.0.0.1:11434/v1"
        "#,
    )
    .unwrap();
    let config = Config::cargar(&ruta_config).unwrap();
    let selector =
        SelectorProveedor::desde_config(&config, temporal.path(), temporal.path()).unwrap();
    assert_eq!(selector.idioma_escriba(), Idioma::Es);
    assert_eq!(selector.idioma_override(), Some(Idioma::Es));

    selector.cambiar_idioma_escriba(Idioma::En).unwrap();
    assert_eq!(selector.idioma_escriba(), Idioma::En);
    assert_eq!(selector.idioma_override(), Some(Idioma::En));

    let recargado =
        SelectorProveedor::desde_config(&config, temporal.path(), temporal.path()).unwrap();
    assert_eq!(recargado.idioma_escriba(), Idioma::En);
}
