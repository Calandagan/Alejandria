use std::collections::HashSet;
use std::fs;
use std::sync::Arc;

use alejandria::biblioteca::Biblioteca;
use alejandria::config::{Config, Idioma};
use alejandria::conversaciones::{Conversacion, Mensaje, Rol, guardar_copia};
use alejandria::escriba::FALLO_VALIDACION;
use alejandria::escriba::selector::SelectorProveedor;
use alejandria::indice::{DocIndexado, Indice, TipoDoc, TipoTrabajo};
use alejandria::proyectos::cargar_proyectos;
use alejandria::reconstruccion;
use alejandria::modelo::{
    Acta, Agente, Cambio, Decision, EstadoDecision, EstadoIdea, EstadoIntegracion, Idea, Origen,
    PaginaComponente, Prueba, ResultadoPrueba, Ubicacion, Verificacion,
};
use alejandria::secretos::{Exclusiones, Filtro};
use alejandria::servicio::herramientas::{doc_de_componente, doc_de_decision, doc_de_idea};
use alejandria::servicio::{
    herramientas::Estado,
    web::{ruta_web, ruta_web_con_opciones, ruta_web_con_selector},
};
use chrono::{DateTime, TimeZone, Utc};
use tempfile::TempDir;
use tower::ServiceExt;

const PROYECTO: &str = "atlas";

/// Un puerto libre elegido al momento (el sistema asigna uno al escuchar en el 0): las pruebas
/// nunca usan el puerto del servidor real, que puede estar encendido todo el tiempo.
fn puerto_libre() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// Un puerto distinto del dado, para los casos de «otro puerto»: usar uno fijo podría coincidir
/// con el puerto libre elegido justo en esa prueba.
fn puerto_distinto(puerto: u16) -> u16 {
    puerto.wrapping_add(1).max(1)
}

struct Banco {
    estado: Arc<Estado>,
    _temporal: TempDir,
    puerto: u16,
}

impl Banco {
    fn nuevo() -> Self {
        let temporal = TempDir::new().unwrap();
        let raiz = temporal.path().join("biblioteca");
        let carpeta = raiz.join(PROYECTO);
        fs::create_dir_all(&carpeta).unwrap();
        fs::write(
            carpeta.join("proyecto.toml"),
            format!("nombre = \"Atlas\"\nslug = \"{PROYECTO}\"\n"),
        )
        .unwrap();
        let filtro = Arc::new(Filtro::nuevo());
        let estado = Arc::new(Estado {
            biblioteca: Biblioteca::abrir(&raiz, filtro.clone()).unwrap(),
            indice: Indice::abrir(&temporal.path().join("indice.db")).unwrap(),
            filtro,
            exclusiones: Exclusiones::desde(&[], temporal.path()).unwrap(),
        });
        Self {
            estado,
            _temporal: temporal,
            puerto: puerto_libre(),
        }
    }


    async fn get(&self, uri: &str) -> (u16, String) {
        let respuesta = ruta_web(self.estado.clone())
            .oneshot(
                axum::http::Request::builder()
                    .uri(uri)
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = respuesta.status().as_u16();
        let cuerpo = axum::body::to_bytes(respuesta.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, String::from_utf8(cuerpo.to_vec()).unwrap())
    }

    /// Envía un formulario con las cabeceras dadas, sin agregar ninguna por su cuenta.
    async fn post(&self, uri: &str, cabeceras: &[(&str, &str)], formulario: &str) -> Respuesta {
        self.enviar(ruta_web(self.estado.clone()), uri, cabeceras, formulario).await
    }

    /// Un formulario que viene de una página de este mismo servidor, como lo manda un navegador.
    async fn post_local(&self, uri: &str, formulario: &str) -> Respuesta {
        let host = format!("127.0.0.1:{}", self.puerto);
        let origin = format!("http://127.0.0.1:{}", self.puerto);
        self.post(uri, &[("host", &host), ("origin", &origin)], formulario).await
    }

    async fn enviar(
        &self,
        router: axum::Router,
        uri: &str,
        cabeceras: &[(&str, &str)],
        formulario: &str,
    ) -> Respuesta {
        let mut peticion = axum::http::Request::builder()
            .method("POST")
            .uri(uri)
            .header("content-type", "application/x-www-form-urlencoded");
        for (nombre, valor) in cabeceras {
            peticion = peticion.header(*nombre, *valor);
        }
        let respuesta = router
            .oneshot(peticion.body(axum::body::Body::from(formulario.to_owned())).unwrap())
            .await
            .unwrap();
        let estado = respuesta.status().as_u16();
        let ubicacion = respuesta
            .headers()
            .get("location")
            .map(|valor| valor.to_str().unwrap().to_owned());
        let cuerpo = axum::body::to_bytes(respuesta.into_body(), usize::MAX).await.unwrap();
        Respuesta { estado, ubicacion, cuerpo: String::from_utf8(cuerpo.to_vec()).unwrap() }
    }

    fn idea(&self, id: &str) -> (Idea, String) {
        self.estado.biblioteca.leer_idea(PROYECTO, id).unwrap()
    }

    /// El autor del último commit de la biblioteca.
    fn autor_del_ultimo_commit(&self) -> String {
        let salida = std::process::Command::new("git")
            .arg("-C")
            .arg(self.estado.biblioteca.raiz())
            .args(["log", "-1", "--format=%an"])
            .output()
            .unwrap();
        assert!(salida.status.success());
        String::from_utf8(salida.stdout).unwrap().trim().to_owned()
    }

    fn commits(&self) -> usize {
        let salida = std::process::Command::new("git")
            .arg("-C")
            .arg(self.estado.biblioteca.raiz())
            .args(["rev-list", "--count", "HEAD"])
            .output()
            .unwrap();
        // Sin ningún commit todavía, `HEAD` no existe.
        if !salida.status.success() {
            return 0;
        }
        String::from_utf8(salida.stdout).unwrap().trim().parse().unwrap()
    }
}

struct Respuesta {
    estado: u16,
    ubicacion: Option<String>,
    cuerpo: String,
}

fn acta(banco: &Banco, que_hice: &str) -> Acta {
    acta_con_ideas(banco, que_hice, "")
}

fn acta_con_ideas(banco: &Banco, que_hice: &str, ideas: &str) -> Acta {
    banco
        .estado
        .biblioteca
        .guardar_acta(Acta {
            id: String::new(),
            proyecto: PROYECTO.into(),
            fecha: Utc::now(),
            agente: Agente {
                herramienta: "codex".into(),
                modelo: Some("modelo-prueba".into()),
            },
            cliente_mcp: "codex-cli".into(),
            carpeta: "D:/Atlas".into(),
            que_hice: que_hice.into(),
            por_que: "Mantener el contexto".into(),
            verificacion_declarada: "cargo test pasó".into(),
            pendiente: "Revisar el cambio".into(),
            archivos_declarados: vec![],
            ideas: ideas.into(),
            sesion: None,
            ubicacion: ubicacion(),
            archivos_git: vec![],
            archivos_sin_commit: 0,
            secretos_eliminados: 0,
        })
        .unwrap()
}

fn ubicacion() -> Ubicacion {
    Ubicacion {
        carpeta: "D:/Atlas".into(),
        rama: Some("main".into()),
        commit: None,
        integracion: EstadoIntegracion::EnRama,
    }
}

fn cambio(id: &str, agente: &str, titulo: &str, fuente: &str) -> Cambio {
    Cambio {
        id: id.into(),
        acta_id: None,
        proyecto: PROYECTO.into(),
        fecha: Utc::now(),
        agente: Agente {
            herramienta: agente.into(),
            modelo: None,
        },
        titulo: titulo.into(),
        componentes: vec!["web".into()],
        ubicacion: ubicacion(),
        archivos: vec![],
        commits: vec![],
        verificacion: Verificacion {
            estado: "pasó".into(),
            pruebas: vec![],
        },
        pendiente: String::new(),
        origen: Origen::Reconstruido,
        fuentes: vec![fuente.into()],
        conversacion_no_identificada: false,
        conversacion_pudo_quedar_incompleta: false,
    }
}

#[tokio::test]
async fn estanteria_lista_proyectos() {
    let banco = Banco::nuevo();
    banco.estado.biblioteca.guardar_ficha(PROYECTO, "   ## Estado del piloto\n", "Biblioteca").unwrap();

    let (estado, html) = banco.get("/").await;

    assert_eq!(estado, 200);
    assert!(html.contains("Atlas"));
    assert!(html.contains("lang=\"es\""));
    assert!(html.contains(">Estado del piloto</p>"));
}

#[tokio::test]
async fn proyecto_muestra_pendiente() {
    let banco = Banco::nuevo();
    let acta = acta(&banco, "Se actualizó el simulador");

    let (estado, html) = banco.get("/p/atlas").await;

    assert_eq!(estado, 200);
    let linea = seccion(&html, "linea-titulo");
    assert!(linea.contains("Pendiente de procesar"));
    assert!(linea.contains(&format!(
        "<h3><a href=\"/e/atlas/{}\">Se actualizó el simulador · {}</a></h3>",
        acta.id, acta.fecha.format("%Y-%m-%d %H:%M UTC")
    )));
    assert!(linea.contains(&format!("Identificador: {}", acta.id)));
    assert!(linea.contains("Qué hizo:"));
    assert!(linea.contains("Por qué:"));
    assert!(linea.contains("Mantener el contexto"));
    assert!(linea.contains("carpeta D:/Atlas"));
    assert!(!linea.contains("[pendiente de procesar] ·"));
}

#[tokio::test]
async fn entrada_enlaza_fuentes() {
    let banco = Banco::nuevo();
    let id = "C-20261205-120000-a001";
    let mut cambio = cambio(id, "codex", "Cambio de prueba", "conv:codex:s1#m3");
    cambio.fuentes.extend([
        "acta:A-20261205-120000-a001".into(),
        "doc:d:/docs/launcher.md".into(),
    ]);
    banco
        .estado
        .biblioteca
        .guardar_cambio(
            &cambio,
            "Cuerpo del cambio",
            "escriba",
        )
        .unwrap();

    let (estado, html) = banco.get(&format!("/e/atlas/{id}")).await;

    assert_eq!(estado, 200);
    assert!(html.contains("href=\"/c/codex/s1#m3\">Mensaje 3 de la conversación s1 (codex)</a>"));
    assert!(html.contains(">Acta A-20261205-120000-a001</"));
    assert!(html.contains(">Documento d:/docs/launcher.md</"));
}

#[tokio::test]
async fn escapa_html() {
    let banco = Banco::nuevo();
    acta(&banco, "<script>alert(1)</script>");

    let (estado, html) = banco.get("/p/atlas").await;

    assert_eq!(estado, 200);
    assert!(html.contains("&#60;script&#62;alert(1)&#60;/script&#62;"));
    assert!(!html.contains("<script"));

    let (estado, html) = banco
        .get("/buscar?q=%22%3E%3Cscript%3Ealert(1)%3C%2Fscript%3E")
        .await;
    assert_eq!(estado, 200);
    assert!(html.contains("value=\"&#34;&#62;&#60;script&#62;alert(1)&#60;/script&#62;\""));
    assert!(!html.contains("<script"));
}

#[tokio::test]
async fn buscar_devuelve_resultados() {
    let banco = Banco::nuevo();
    banco
        .estado
        .indice
        .indexar(&DocIndexado {
            id: "doc:d:/docs/launcher.md".into(),
            proyecto: PROYECTO.into(),
            tipo: TipoDoc::DocProyecto,
            titulo: "Manual del launcher".into(),
            cuerpo: "El launcher inicia el proyecto".into(),
            ruta: "docs/launcher.md".into(),
            fecha: "2026-12-05T12:00:00Z".into(),
            agente: None,
        })
        .unwrap();

    let (estado, html) = banco.get("/buscar?q=launcher").await;

    assert_eq!(estado, 200);
    assert!(html.contains("launcher"));
    let enlace = html
        .split("href=\"")
        .filter_map(|parte| parte.split_once('"').map(|(enlace, _)| enlace))
        .find(|enlace| enlace.starts_with("/e/atlas/doc-"))
        .expect("el resultado debe enlazar al documento");
    let (estado, pagina) = banco.get(enlace).await;
    assert_eq!(estado, 200);
    assert!(pagina.contains("El launcher inicia el proyecto"));
}

#[tokio::test]
async fn filtra_por_agente() {
    let banco = Banco::nuevo();
    for (id, agente, titulo) in [
        ("C-20261205-120000-a002", "codex", "Cambio de Codex"),
        (
            "C-20261205-120001-a003",
            "claude_code",
            "Cambio de Claude",
        ),
    ] {
        banco
            .estado
            .biblioteca
            .guardar_cambio(
                &cambio(id, agente, titulo, "acta:A-20261205-120000-a001"),
                "Cuerpo del cambio",
                "escriba",
            )
            .unwrap();
    }

    let (estado, html) = banco.get("/p/atlas?agente=codex").await;

    assert_eq!(estado, 200);
    let linea_de_tiempo = seccion(&html, "linea-titulo");
    assert!(linea_de_tiempo.contains("Cambio de Codex"));
    assert!(!linea_de_tiempo.contains("Cambio de Claude"));
}

fn seccion<'a>(html: &'a str, encabezado: &str) -> &'a str {
    html.split_once(&format!("<section aria-labelledby=\"{encabezado}\">"))
        .unwrap()
        .1
        .split_once("</section>")
        .unwrap()
        .0
}

fn registrar_proyecto(banco: &Banco, slug: &str, nombre: &str) {
    let carpeta = banco.estado.biblioteca.raiz().join(slug);
    fs::create_dir_all(&carpeta).unwrap();
    fs::write(
        carpeta.join("proyecto.toml"),
        format!("nombre = \"{nombre}\"\nslug = \"{slug}\"\n"),
    )
    .unwrap();
}

#[tokio::test]
async fn donde_quedamos_muestra_secciones_enlazadas_y_usa_el_slug_exacto() {
    let banco = Banco::nuevo();
    registrar_proyecto(&banco, "otro", PROYECTO);
    banco.estado.biblioteca.guardar_ficha(PROYECTO, "# Ficha del piloto\n", "Biblioteca").unwrap();
    banco.estado.biblioteca.guardar_ficha("otro", "# Ficha ajena\n", "Biblioteca").unwrap();
    let acta = acta_con_ideas(&banco, "Se actualizó el simulador", "Comparar con el piloto");
    let indice = &banco.estado.indice;
    let trabajo = indice.encolar(TipoTrabajo::ProcesarActa, PROYECTO, &acta.id).unwrap();
    indice.tomar_trabajo(Utc::now()).unwrap().unwrap();
    indice.fallar_trabajo(trabajo, "Falló el escriba", None).unwrap();

    let (estado, html) = banco.get("/p/atlas").await;

    assert_eq!(estado, 200);
    let donde = seccion(&html, "donde-titulo");
    for titulo in ["Ficha", "Últimos cambios", "Pendiente", "Ideas", "Avisos"] {
        assert!(donde.contains(&format!("<h3>{titulo}</h3>")), "{titulo}");
    }
    assert_eq!(donde.matches("<ul>").count(), 5);
    assert!(!donde.contains("# "));
    assert!(!donde.contains("Ficha ajena"));
    assert!(donde.contains("Ficha del piloto"));
    assert!(donde.contains("href=\"/p/atlas/ficha\">Ver ficha completa</a>"));
    assert!(donde.contains("Revisar el cambio"));
    assert!(donde.contains("Comparar con el piloto"));
    assert!(donde.contains("Falló el escriba"));
    assert!(donde.contains(&format!(
        "<a href=\"/e/atlas/{}\">Se actualizó el simulador</a>",
        acta.id
    )));
}

#[tokio::test]
async fn donde_quedamos_limita_la_ventana_y_la_ficha() {
    let banco = Banco::nuevo();
    let ficha = format!("{} fuera de la ficha", "a".repeat(1200));
    banco.estado.biblioteca.guardar_ficha(PROYECTO, &ficha, "Biblioteca").unwrap();
    for numero in 0..9 {
        let id = format!("C-20261205-12000{numero}-a001");
        let titulo = format!("Cambio número {numero}");
        let mut entrada = cambio(&id, "codex", &titulo, "acta:A-20261205-120000-a001");
        entrada.fecha -= chrono::Duration::seconds(8 - numero);
        banco.estado.biblioteca.guardar_cambio(&entrada, "Detalle", "escriba").unwrap();
    }

    let (estado, html) = banco.get("/p/atlas").await;

    assert_eq!(estado, 200);
    let donde = seccion(&html, "donde-titulo");
    assert_eq!(donde.matches("href=\"/e/atlas/").count(), 8);
    assert!(!donde.contains("Cambio número 0"));
    assert!(donde.contains("fuera de la ficha"));
    assert!(seccion(&html, "linea-titulo").contains("Cambio número 0"));
}

#[tokio::test]
async fn ficha_completa_tiene_una_vista_web_enlazada() {
    let banco = Banco::nuevo();
    let texto = format!("# Qué es\n\n{}\n\n# Estado y reglas clave\n\nMARCADOR_COMPLETO", "detalle ".repeat(300));
    banco.estado.biblioteca.guardar_ficha(PROYECTO, &texto, "Biblioteca").unwrap();

    let (estado, html) = banco.get("/p/atlas/ficha").await;

    assert_eq!(estado, 200);
    assert!(html.contains("MARCADOR_COMPLETO"));
    assert!(html.contains("<pre"));
}

#[tokio::test]
async fn ficha_ilegible_de_otro_proyecto_no_afecta_sus_vecinos() {
    let banco = Banco::nuevo();
    registrar_proyecto(&banco, "otro", "Otro");
    fs::write(
        banco.estado.biblioteca.raiz().join("otro/FICHA.md"),
        [0xff],
    )
    .unwrap();
    let acta = acta(&banco, "Acta legible");

    for uri in ["/p/atlas".into(), format!("/e/atlas/{}", acta.id)] {
        assert_eq!(banco.get(&uri).await.0, 200, "{uri}");
    }
}

#[tokio::test]
async fn pagina_de_error_conserva_la_navegacion_y_el_pie() {
    let banco = Banco::nuevo();
    for (uri, codigo) in [
        ("/p/ausente", 404),
        ("/p/atlas?desde=ayer", 400),
    ] {
        let (estado, html) = banco.get(uri).await;
        assert_eq!(estado, codigo);
        assert!(html.contains("href=\"#contenido\">Saltar al contenido"));
        assert!(html.contains("<nav aria-label=\"Navegación principal\">"));
        assert!(html.contains("<footer><p>Biblioteca local de proyectos</p></footer>"));
    }
}

#[tokio::test]
async fn acta_recorta_el_titulo_y_conserva_el_texto_completo() {
    let banco = Banco::nuevo();
    let texto = format!("{} final del acta", "á".repeat(119));
    let acta = acta(&banco, &texto);

    let (estado, html) = banco.get(&format!("/e/atlas/{}", acta.id)).await;

    assert_eq!(estado, 200);
    let titulo = html.split_once("<h1>").unwrap().1.split_once("</h1>").unwrap().0;
    assert_eq!(titulo.chars().count(), 120);
    assert!(html.contains(&format!("<title>{titulo} · Alejandría</title>")));
    assert!(html.contains(&format!("<h2>Qué se hizo</h2>\n    <div class=\"cuerpo\">{texto}</div>")));
}

#[tokio::test]
async fn cambio_muestra_las_ideas_de_su_acta_y_el_resumen_compartido() {
    let banco = Banco::nuevo();
    let acta = acta_con_ideas(&banco, "Revisión del launcher", "Medir el próximo arranque");
    let id = "C-20261205-120000-a001";
    let mut cambio = cambio(id, "codex", "Cambio con pruebas", "commit:1234");
    cambio.acta_id = Some(acta.id);
    cambio.verificacion.pruebas.push(Prueba {
        que: "cargo test\n--test web".into(),
        donde: "Local".into(),
        resultado: ResultadoPrueba::Paso,
        evidencia: "Una prueba\ncorrecta".into(),
    });
    banco.estado.biblioteca.guardar_cambio(&cambio, "Detalle", "escriba").unwrap();

    let (estado, html) = banco.get(&format!("/e/atlas/{id}")).await;

    assert_eq!(estado, 200);
    assert!(html.contains("<h2>Ideas</h2>"));
    assert!(html.contains("Medir el próximo arranque"));
    assert!(html.contains("1 pasó"), "{html}");
    assert!(html.contains("pasó: cargo test --test web (Una prueba correcta)"), "{html}");
    assert!(html.contains("Revisión del launcher"));
    assert!(html.contains("Mantener el contexto"));
    let (_, html) = banco.get("/p/atlas").await;
    let linea = seccion(&html, "linea-titulo");
    assert!(linea.contains("Verificación: <span class=\"texto\">1 pasó</span>"), "{linea}");
    assert!(!linea.contains("cargo test --test web"), "{linea}");
    assert!(linea
        .contains("Por qué: <span class=\"texto\">Mantener el contexto</span>"));
}

#[tokio::test]
async fn entrada_muestra_resumen_y_detalle_plegado_con_la_fuente_enlazada() {
    let banco = Banco::nuevo();
    let id = "C-20261205-120000-a001";
    let mut cambio = cambio(id, "codex", "Cambio con pruebas", "commit:1234");
    cambio.verificacion.pruebas = vec![
        Prueba {
            que: r"pytest tests\test_alpha.py tests/test_beta.py".into(),
            donde: "Local".into(),
            resultado: ResultadoPrueba::Paso,
            evidencia: "conv:codex:s1#m3".into(),
        },
        Prueba {
            que: "Comprobación manual genérica del menú".into(),
            donde: "Local".into(),
            resultado: ResultadoPrueba::NoConcluyente,
            evidencia: "acta:A-20261205-120000-a001 (declarado, sin evidencia)".into(),
        },
    ];
    banco.estado.biblioteca.guardar_cambio(&cambio, "Detalle", "escriba").unwrap();

    let (estado, html) = banco.get(&format!("/e/atlas/{id}")).await;

    assert_eq!(estado, 200);
    assert!(html.contains("<h2>Verificación</h2>"), "{html}");
    assert!(html.contains("1 pasó, 1 sin conclusión"), "{html}");
    assert!(html.contains("<details>"), "{html}");
    assert!(html.contains("<summary>ver detalle</summary>"), "{html}");
    assert!(html.contains("pasó: test_alpha.py, test_beta.py"), "{html}");
    assert!(html.contains("href=\"/c/codex/s1#m3\">conv:codex:s1#m3</a>"), "{html}");
    assert!(
        html.contains("declarado por el agente, sin evidencia: Comprobación manual genérica del menú (acta:A-20261205-120000-a001)"),
        "{html}"
    );
    assert!(!html.contains(r"tests\test_alpha"), "{html}");
    assert!(!html.contains("pytest tests"), "{html}");

    let (_, html) = banco.get("/p/atlas").await;
    let linea = seccion(&html, "linea-titulo");
    assert!(linea.contains("Verificación: <span class=\"texto\">1 pasó, 1 sin conclusión</span>"), "{linea}");
    assert!(!linea.contains("test_alpha"), "{linea}");
}

#[tokio::test]
async fn cambio_sin_acta_omite_la_seccion_de_ideas() {
    let banco = Banco::nuevo();
    let id = "C-20261205-120000-a001";
    let cambio = cambio(id, "codex", "Cambio independiente", "commit:1234");
    banco.estado.biblioteca.guardar_cambio(&cambio, "Detalle", "escriba").unwrap();

    let (estado, html) = banco.get(&format!("/e/atlas/{id}")).await;

    assert_eq!(estado, 200);
    assert!(!html.contains("<h2>Ideas</h2>"));
    assert!(!html.contains("Sin ideas registradas"));
}

#[tokio::test]
async fn conversacion_respeta_las_anclas_reales_y_conserva_la_cita() {
    let banco = Banco::nuevo();
    let fecha = Utc::now();
    let cita = "### m1 · usuario · x";
    let copia = Conversacion {
        herramienta: "codex".into(),
        sesion: "s1".into(),
        cwd: "D:/Atlas".into(),
        rama: None,
        modelo: None,
        inicio: fecha,
        fin: fecha,
        mensajes: vec![
            Mensaje {
                n: 1,
                rol: Rol::Usuario,
                fecha,
                texto: format!("Una cita\n{cita}\nFin de la cita"),
            },
            Mensaje {
                n: 2,
                rol: Rol::Asistente,
                fecha,
                texto: "Respuesta real".into(),
            },
        ],
        ediciones: vec![],
        pruebas: vec![],
        tokens: None,
        reconocidos: Default::default(),
        no_reconocidos: Default::default(),
    };
    let dir = banco.estado.biblioteca.raiz().join("atlas/conversaciones");
    let (_, documento) = guardar_copia(&copia, PROYECTO, &banco.estado.filtro, &dir).unwrap();
    banco.estado.indice.indexar(&documento).unwrap();

    let (estado, html) = banco.get("/c/codex/s1").await;

    assert_eq!(estado, 200);
    assert_eq!(html.matches("id=\"m1\"").count(), 1);
    assert_eq!(html.matches("id=\"m2\"").count(), 1);
    let ids: Vec<_> = html
        .split(" id=\"")
        .skip(1)
        .map(|atributo| atributo.split_once('"').unwrap().0)
        .collect();
    assert_eq!(ids.iter().filter(|id| id.starts_with('m')).count(), 2);
    assert_eq!(ids.iter().collect::<HashSet<_>>().len(), ids.len());
    assert!(html.contains(&format!("Una cita\n{cita}\nFin de la cita")));
    assert!(html.contains("href=\"/p/atlas\">Atlas</a>"));
}

#[tokio::test]
async fn alias_documento_rechaza_formatos_invalidos_y_aisla_proyectos() {
    let banco = Banco::nuevo();
    registrar_proyecto(&banco, "otro", "Otro");
    for (proyecto, ruta) in [("otro", "a"), ("ausente", "b")] {
        banco
            .estado
            .indice
            .indexar(&DocIndexado {
                id: format!("doc:{ruta}"),
                proyecto: proyecto.into(),
                tipo: TipoDoc::DocProyecto,
                titulo: "Documento de otro proyecto".into(),
                cuerpo: "Contenido de otro proyecto".into(),
                ruta: ruta.into(),
                fecha: "2026-12-05T12:00:00Z".into(),
                agente: None,
            })
            .unwrap();
    }

    assert_eq!(banco.get("/e/otro/doc-646f633a61").await.0, 200);
    for uri in [
        "/e/atlas/doc-zz",
        "/e/otro/doc-646f633a6",
        "/e/otro/doc-646F633A61",
        "/e/atlas/doc-646f633a61",
        "/e/ausente/doc-646f633a62",
    ] {
        assert_eq!(banco.get(uri).await.0, 404, "{uri}");
    }
    let (estado, html) = banco.get("/buscar?proyecto=ausente").await;
    assert!(estado == 404 || (estado == 200 && html.contains("No hay resultados")));
}

#[tokio::test]
async fn busqueda_vacia_solo_muestra_el_formulario_y_los_proyectos() {
    let banco = Banco::nuevo();
    registrar_proyecto(&banco, "otro", "Otro proyecto");
    let (estado, html) = banco.get("/buscar?q=%20&proyecto=otro").await;

    assert_eq!(estado, 200);
    assert!(html.contains("<select id=\"proyecto\" name=\"proyecto\">"));
    assert!(html.contains("<option value=\"\">Todos</option>"));
    assert!(html.contains("<option value=\"atlas\">Atlas</option>"));
    assert!(html.contains("<option value=\"otro\" selected>Otro proyecto</option>"));
    assert!(!html.contains("id=\"resultados-titulo\""));
    assert!(!html.contains("No hay resultados"));

    let (estado, html) = banco.get("/buscar?q=ausente").await;
    assert_eq!(estado, 200);
    assert!(html.contains("No hay resultados"));
}

#[tokio::test]
async fn estilo_respeta_la_fuente_del_navegador_y_el_ancho_de_la_ventana() {
    let banco = Banco::nuevo();
    let (estado, css) = banco.get("/estilo.css").await;

    assert_eq!(estado, 200);
    assert!(css.split_once(":root {").unwrap().1.split('}').next().unwrap()
        .contains("font-size: 112.5%;"));
    assert!(css.split_once("body {").unwrap().1.split('}').next().unwrap()
        .contains("min-width: 0;"));
}

#[tokio::test]
async fn rutas_con_puntos_o_barras_dan_404() {
    let banco = Banco::nuevo();

    for uri in [
        "/p/..%2F..%2Fsecreto",
        "/e/atlas/..%2F..%2Fsecreto",
        "/c/codex/..%2F..%2Fsecreto",
        "/p/..",
        "/c/codex/..",
    ] {
        let (estado, html) = banco.get(uri).await;
        assert_eq!(estado, 404, "la ruta {uri} devolvió {estado}: {html}");
    }
}

#[tokio::test]
async fn r2_la_entrada_muestra_el_aviso_de_conversacion() {
    let banco = Banco::nuevo();
    let id = "C-20261205-120000-a001";
    let mut cambio = cambio(id, "codex", "Cambio de prueba", "conv:codex:s1#m3");
    cambio.conversacion_pudo_quedar_incompleta = true;
    banco.estado.biblioteca.guardar_cambio(&cambio, "Cuerpo", "escriba").unwrap();
    let (estado, html) = banco.get(&format!("/e/{PROYECTO}/{id}")).await;
    assert_eq!(estado, 200);
    assert!(html.contains("Conversación") && html.contains("pudo quedar incompleta"), "{html}");
}

fn dia(dia: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, dia, 12, 0, 0).unwrap()
}

fn idea(id: &str, titulo: &str, estado: EstadoIdea, dia_actualizada: u32) -> Idea {
    Idea {
        id: id.into(),
        proyecto: PROYECTO.into(),
        titulo: titulo.into(),
        estado,
        componentes: vec!["motor".into()],
        fecha: dia(1),
        actualizada: dia(dia_actualizada),
        origen: Origen::Reconstruido,
        fuentes: vec!["conv:codex:s1#m3".into(), "commit:abc1234".into()],
        revisada: false,
    }
}

fn guardar_idea(banco: &Banco, idea: &Idea, cuerpo: &str) {
    banco.estado.biblioteca.guardar_idea(idea, cuerpo, "reconstructor").unwrap();
    banco.estado.indice.indexar(&doc_de_idea(idea, cuerpo)).unwrap();
}

fn decision(id: &str, titulo: &str, estado: EstadoDecision, dia_actualizada: u32) -> Decision {
    Decision {
        id: id.into(),
        proyecto: PROYECTO.into(),
        titulo: titulo.into(),
        estado,
        componentes: vec!["indice".into()],
        fecha: dia(1),
        actualizada: dia(dia_actualizada),
        origen: Origen::Reconstruido,
        fuentes: vec!["conv:codex:s1#m4".into()],
        revisada: false,
    }
}

fn guardar_decision(banco: &Banco, decision: &Decision, cuerpo: &str) {
    banco.estado.biblioteca.guardar_decision(decision, cuerpo, "reconstructor").unwrap();
    banco.estado.indice.indexar(&doc_de_decision(decision, cuerpo)).unwrap();
}

fn pagina(componente: &str) -> PaginaComponente {
    PaginaComponente {
        proyecto: PROYECTO.into(),
        componente: componente.into(),
        actualizada: dia(3),
        origen: Origen::Reconstruido,
        fuentes: vec!["conv:codex:s1#m3".into(), "acta:A-20261205-120000-a001".into()],
        incorporados: Vec::new(),
    }
}

fn guardar_pagina(banco: &Banco, pagina: &PaginaComponente, cuerpo: &str) {
    banco.estado.biblioteca.guardar_componente(pagina, cuerpo, "reconstructor").unwrap();
    banco.estado.indice.indexar(&doc_de_componente(pagina, cuerpo)).unwrap();
}

#[tokio::test]
async fn tablero_de_ideas_agrupa_por_estado() {
    let banco = Banco::nuevo();
    let mut terminada = idea("I-0000a001", "Idea terminada", EstadoIdea::Hecha, 1);
    terminada.revisada = true;
    for (idea, cuerpo) in [
        (terminada, "Ya está hecha."),
        (idea("I-0000a002", "Idea en curso", EstadoIdea::AMedias, 2), "Falta la mitad."),
        (idea("I-0000a003", "Idea más reciente", EstadoIdea::AMedias, 3), "Falta todo."),
        (idea("I-0000a004", "Idea descartada", EstadoIdea::Abandonada, 4), "Se dejó."),
    ] {
        guardar_idea(&banco, &idea, cuerpo);
    }

    let (estado, html) = banco.get("/p/atlas/ideas").await;

    assert_eq!(estado, 200);
    assert_eq!(html.matches("<h1>").count(), 1);
    let posiciones: Vec<_> = ["estado-hecha", "estado-a-medias", "estado-abandonada", "estado-enterrada"]
        .iter()
        .map(|id| html.find(&format!("<section aria-labelledby=\"{id}\">")).unwrap_or_else(|| panic!("{id}")))
        .collect();
    assert!(posiciones.windows(2).all(|par| par[0] < par[1]), "las secciones van en orden de estado");
    let hecha = seccion(&html, "estado-hecha");
    assert!(hecha.contains("<h2 id=\"estado-hecha\">Hecha (1)</h2>"), "{hecha}");
    assert!(hecha.contains("<a href=\"/p/atlas/idea/I-0000a001\">Idea terminada</a>"), "{hecha}");
    assert!(hecha.contains("I-0000a001") && hecha.contains(">revisada</span>"), "{hecha}");
    let a_medias = seccion(&html, "estado-a-medias");
    assert!(a_medias.contains("<h2 id=\"estado-a-medias\">A medias (2)</h2>"), "{a_medias}");
    assert!(a_medias.find("Idea más reciente").unwrap() < a_medias.find("Idea en curso").unwrap());
    assert_eq!(a_medias.matches(">sin revisar</span>").count(), 2, "{a_medias}");
    assert!(!a_medias.contains("Idea terminada") && !a_medias.contains("Idea descartada"));
    assert!(seccion(&html, "estado-abandonada").contains("<h2 id=\"estado-abandonada\">Abandonada (1)</h2>"));
    let enterrada = seccion(&html, "estado-enterrada");
    assert!(enterrada.contains("<h2 id=\"estado-enterrada\">Enterrada (0)</h2>"), "{enterrada}");
    assert!(enterrada.contains("Ninguna idea en este estado."), "{enterrada}");
}

#[tokio::test]
async fn detalle_de_idea_ofrece_el_formulario_de_estado_y_el_boton_de_revision() {
    let banco = Banco::nuevo();
    guardar_idea(&banco, &idea("I-0000a002", "Idea en curso", EstadoIdea::AMedias, 2), "Falta la mitad.");

    let (estado, html) = banco.get("/p/atlas/idea/I-0000a002").await;

    assert_eq!(estado, 200);
    assert!(html.contains("<h1>Idea en curso</h1>"), "{html}");
    assert!(html.contains("Falta la mitad."));
    assert!(html.contains("Estado actual: <span class=\"estado\">A medias</span>"), "{html}");
    assert!(html.contains("Origen: reconstruido"));
    assert!(html.contains("href=\"/c/codex/s1#m3\">Mensaje 3 de la conversación s1 (codex)</a>"));
    assert!(html.contains("commit:abc1234"));
    assert!(html.contains("href=\"/p/atlas/ideas\""));
    // El formulario del estado: etiqueta enlazada, cuatro opciones y la actual marcada.
    assert!(html.contains("<form method=\"post\" action=\"/p/atlas/idea/I-0000a002/estado\""), "{html}");
    assert!(html.contains("<label for=\"estado\">Estado de la idea</label>"));
    assert!(html.contains("<select id=\"estado\" name=\"estado\">"));
    for opcion in [
        "<option value=\"hecha\">Hecha</option>",
        "<option value=\"a_medias\" selected>A medias</option>",
        "<option value=\"abandonada\">Abandonada</option>",
        "<option value=\"enterrada\">Enterrada</option>",
    ] {
        assert!(html.contains(opcion), "{opcion}");
    }
    assert!(html.contains("<form method=\"post\" action=\"/p/atlas/idea/I-0000a002/revisada\""));
    assert!(html.contains(">Marcar como revisada</button>"));
    assert!(html.contains("Revisión: <span class=\"estado\">Sin revisar</span>"), "{html}");
    // Los encabezados bajan de uno en uno.
    assert_eq!(html.matches("<h1>").count(), 1);
    assert!(html.find("<h1>").unwrap() < html.find("<h2").unwrap());
    assert!(!html.contains("<h3"));
}

#[tokio::test]
async fn cambiar_estado_de_idea_exige_origen_local() {
    let banco = Banco::nuevo();
    guardar_idea(&banco, &idea("I-0000a002", "Idea en curso", EstadoIdea::AMedias, 2), "Falta la mitad.");
    let uri = "/p/atlas/idea/I-0000a002/estado";
    let commits = banco.commits();

    // Todo lo que no sea `Origin` igual a `http://<Host>` (o un `Referer` del mismo host sin
    // `Origin`) se rechaza sin escribir.
    let host_local = format!("127.0.0.1:{}", banco.puerto);
    let origen_otro_puerto = format!("http://127.0.0.1:{}", puerto_distinto(banco.puerto));
    let referer_ajeno = format!("http://otro.example/http://{host_local}/");
    let referer_local = format!("http://{host_local}/p/atlas");
    let origen_https = format!("https://{host_local}");
    let rechazadas: [&[(&str, &str)]; 8] = [
        &[("host", &host_local)],
        &[],
        &[("host", &host_local), ("origin", "http://otro.example")],
        &[("host", &host_local), ("origin", &origen_otro_puerto)],
        &[("host", &host_local), ("origin", "null")],
        &[("host", &host_local), ("referer", &referer_ajeno)],
        // Un `Origin` que no coincide manda sobre un `Referer` que sí.
        &[
            ("host", &host_local),
            ("origin", "http://otro.example"),
            ("referer", &referer_local),
        ],
        &[("host", &host_local), ("origin", &origen_https)],
    ];
    for cabeceras in rechazadas {
        let respuesta = banco.post(uri, cabeceras, "estado=abandonada").await;
        assert_eq!(respuesta.estado, 403, "{cabeceras:?}");
        assert_eq!(banco.idea("I-0000a002").0.estado, EstadoIdea::AMedias, "{cabeceras:?}");
        assert_eq!(banco.commits(), commits, "{cabeceras:?} no debe escribir");
    }

    let respuesta = banco.post_local(uri, "estado=abandonada").await;

    assert_eq!(respuesta.estado, 303);
    assert_eq!(respuesta.ubicacion.as_deref(), Some("/p/atlas/idea/I-0000a002"));
    let (guardada, cuerpo) = banco.idea("I-0000a002");
    assert_eq!(guardada.estado, EstadoIdea::Abandonada);
    assert_eq!(cuerpo, "Falta la mitad.");
    assert!(guardada.actualizada > dia(2), "el cambio de estado actualiza la fecha");
    assert_eq!(banco.autor_del_ultimo_commit(), "usuario (web)");
    // La búsqueda también ve el estado nuevo.
    let indexada = banco.estado.indice.obtener("I-0000a002").unwrap().unwrap();
    assert!(indexada.cuerpo.starts_with("Estado: abandonada"), "{}", indexada.cuerpo);
    let (_, html) = banco.get("/p/atlas/idea/I-0000a002").await;
    assert!(html.contains("Estado actual: <span class=\"estado\">Abandonada</span>"), "{html}");
}

#[tokio::test]
async fn el_origen_se_compara_con_el_host_de_la_peticion() {
    let banco = Banco::nuevo();
    guardar_idea(&banco, &idea("I-0000a002", "Idea en curso", EstadoIdea::AMedias, 2), "Texto.");
    let uri = "/p/atlas/idea/I-0000a002/estado";
    let host_local = format!("127.0.0.1:{}", banco.puerto);
    let referer_local = format!("http://{host_local}/p/atlas/idea/I-0000a002");
    let host_mayusculas = format!("LocalHost:{}", banco.puerto);
    let origen_local = format!("http://localhost:{}", banco.puerto);
    let host_localhost = format!("localhost:{}", banco.puerto);
    let origen_mayusculas = format!("http://LOCALHOST:{}", banco.puerto);
    let aceptadas: [(&[(&str, &str)], EstadoIdea, &str); 3] = [
        // Sin `Origin`, un `Referer` del mismo host basta.
        (
            &[("host", &host_local), ("referer", &referer_local)],
            EstadoIdea::Hecha,
            "hecha",
        ),
        // El host no distingue mayúsculas.
        (
            &[("host", &host_mayusculas), ("origin", &origen_local)],
            EstadoIdea::Enterrada,
            "enterrada",
        ),
        (
            &[("host", &host_localhost), ("origin", &origen_mayusculas)],
            EstadoIdea::AMedias,
            "a_medias",
        ),
    ];

    for (cabeceras, esperado, valor) in aceptadas {
        let respuesta = banco.post(uri, cabeceras, &format!("estado={valor}")).await;
        assert_eq!(respuesta.estado, 303, "{cabeceras:?}");
        assert_eq!(banco.idea("I-0000a002").0.estado, esperado, "{cabeceras:?}");
    }
}

#[tokio::test]
async fn los_post_tambien_pasan_por_la_validacion_global_de_host_y_origen() {
    let banco = Banco::nuevo();
    guardar_idea(&banco, &idea("I-0000a002", "Idea en curso", EstadoIdea::AMedias, 2), "Texto.");
    let uri = "/p/atlas/idea/I-0000a002/estado";
    let router = || alejandria::app::router(banco.estado.clone(), None, banco.puerto);

    // Un host que no es el local no pasa aunque el `Origin` coincida con él.
    let ajeno = [("host", "otro.example"), ("origin", "http://otro.example")];
    let respuesta = banco.enviar(router(), uri, &ajeno, "estado=hecha").await;
    assert_eq!(respuesta.estado, 403);
    assert_eq!(banco.idea("I-0000a002").0.estado, EstadoIdea::AMedias);

    let host_local = format!("127.0.0.1:{}", banco.puerto);
    let origen_local = format!("http://127.0.0.1:{}", banco.puerto);
    let locales = [("host", host_local.as_str()), ("origin", origen_local.as_str())];
    let respuesta = banco.enviar(router(), uri, &locales, "estado=hecha").await;
    assert_eq!(respuesta.estado, 303);
    assert_eq!(banco.idea("I-0000a002").0.estado, EstadoIdea::Hecha);
}

#[tokio::test]
async fn estado_invalido_o_idea_ausente_no_escriben() {
    let banco = Banco::nuevo();
    guardar_idea(&banco, &idea("I-0000a002", "Idea en curso", EstadoIdea::AMedias, 2), "Texto.");
    let commits = banco.commits();

    for formulario in ["estado=volando", "estado=", "otro=hecha", ""] {
        let respuesta = banco.post_local("/p/atlas/idea/I-0000a002/estado", formulario).await;
        assert_eq!(respuesta.estado, 400, "{formulario}");
        assert!(respuesta.cuerpo.contains("<h1>"), "la respuesta usa la página de error");
    }
    for (uri, formulario) in [
        ("/p/atlas/idea/I-0000ffff/estado", "estado=hecha"),
        ("/p/atlas/idea/I-0000ffff/revisada", ""),
        ("/p/ausente/idea/I-0000a002/estado", "estado=hecha"),
        ("/p/ausente/idea/I-0000a002/revisada", ""),
        ("/p/atlas/idea/..%2Fatlas/estado", "estado=hecha"),
        ("/p/..%2Fatlas/idea/I-0000a002/revisada", ""),
        ("/p/ausente/revision/ficha", ""),
    ] {
        let respuesta = banco.post_local(uri, formulario).await;
        assert_eq!(respuesta.estado, 404, "{uri}");
    }

    assert_eq!(banco.idea("I-0000a002").0.estado, EstadoIdea::AMedias);
    assert_eq!(banco.commits(), commits, "nada de lo anterior debe escribir");
    for uri in ["/p/atlas/idea/I-0000ffff", "/p/ausente/idea/I-0000a002", "/p/ausente/ideas", "/p/ausente/decisiones", "/p/atlas/idea/..%2Fx"] {
        assert_eq!(banco.get(uri).await.0, 404, "{uri}");
    }
}

#[tokio::test]
async fn marcar_idea_como_revisada() {
    let banco = Banco::nuevo();
    guardar_idea(&banco, &idea("I-0000a002", "Idea en curso", EstadoIdea::AMedias, 2), "Falta la mitad.");
    let uri = "/p/atlas/idea/I-0000a002/revisada";
    let commits = banco.commits();
    // El formulario manda la huella de lo que la página mostró.
    let (_, pagina) = banco.get("/p/atlas/idea/I-0000a002").await;
    let formulario = format!("huella={}", huella_mostrada(&pagina));

    let host_local = format!("127.0.0.1:{}", banco.puerto);
    let sin_origen = banco.post(uri, &[("host", &host_local)], &formulario).await;
    assert_eq!(sin_origen.estado, 403);
    assert!(!banco.idea("I-0000a002").0.revisada);
    assert_eq!(banco.commits(), commits);

    let respuesta = banco.post_local(uri, &formulario).await;

    assert_eq!(respuesta.estado, 303);
    assert_eq!(respuesta.ubicacion.as_deref(), Some("/p/atlas/idea/I-0000a002"));
    let (guardada, cuerpo) = banco.idea("I-0000a002");
    assert!(guardada.revisada);
    assert_eq!((guardada.estado, guardada.actualizada), (EstadoIdea::AMedias, dia(2)));
    assert_eq!(cuerpo, "Falta la mitad.");
    assert_eq!(banco.autor_del_ultimo_commit(), "usuario (web)");
    let (_, html) = banco.get("/p/atlas/idea/I-0000a002").await;
    assert!(html.contains("Revisión: <span class=\"estado\">Revisada</span>"), "{html}");
    assert!(!html.contains("Marcar como revisada"), "ya no hace falta el botón");
    let (_, tablero) = banco.get("/p/atlas/ideas").await;
    assert!(seccion(&tablero, "estado-a-medias").contains(">revisada</span>"));
    // Repetirlo no escribe otra vez.
    let commits = banco.commits();
    assert_eq!(banco.post_local(uri, &formulario).await.estado, 303);
    assert_eq!(banco.commits(), commits);
}

/// Una página que se quedó abierta mientras la reconstrucción reescribía la idea no puede dar por
/// revisado lo que la persona nunca vio.
#[tokio::test]
async fn idea_cambiada_despues_de_mostrarse_no_se_marca_revisada() {
    let banco = Banco::nuevo();
    guardar_idea(&banco, &idea("I-0000a002", "Idea en curso", EstadoIdea::AMedias, 2), "Falta la mitad.");
    let uri = "/p/atlas/idea/I-0000a002/revisada";
    let (_, pagina) = banco.get("/p/atlas/idea/I-0000a002").await;
    let vieja = huella_mostrada(&pagina);

    // La reconstrucción reescribe el texto de la idea con la página aún abierta.
    guardar_idea(&banco, &idea("I-0000a002", "Idea en curso", EstadoIdea::AMedias, 2), "Texto nuevo de la reconstrucción.");
    let commits = banco.commits();

    for formulario in [format!("huella={vieja}"), "huella=".into(), "otro=1".into(), String::new()] {
        let respuesta = banco.post_local(uri, &formulario).await;
        assert_eq!(respuesta.estado, 303, "{formulario}");
        assert_eq!(respuesta.ubicacion.as_deref(), Some("/p/atlas/idea/I-0000a002"), "{formulario}");
        assert!(!banco.idea("I-0000a002").0.revisada, "{formulario}");
        assert_eq!(banco.commits(), commits, "{formulario} no debe escribir");
    }
    // Al volver a la página se ve el texto nuevo, sin revisar y con una huella nueva.
    let (_, pagina) = banco.get("/p/atlas/idea/I-0000a002").await;
    assert!(pagina.contains("Texto nuevo de la reconstrucción."));
    assert!(pagina.contains("Revisión: <span class=\"estado\">Sin revisar</span>"), "{pagina}");
    let actual = huella_mostrada(&pagina);
    assert_ne!(actual, vieja);

    // También cuenta un cambio solo del encabezado: otro título invalida la huella mostrada.
    guardar_idea(&banco, &idea("I-0000a002", "Otro título", EstadoIdea::AMedias, 2), "Texto nuevo de la reconstrucción.");
    assert_eq!(banco.post_local(uri, &format!("huella={actual}")).await.estado, 303);
    assert!(!banco.idea("I-0000a002").0.revisada);

    // Con la huella de lo que se muestra ahora, sí se marca.
    let (_, pagina) = banco.get("/p/atlas/idea/I-0000a002").await;
    let respuesta = banco.post_local(uri, &format!("huella={}", huella_mostrada(&pagina))).await;
    assert_eq!(respuesta.estado, 303);
    assert!(banco.idea("I-0000a002").0.revisada);
    assert_eq!(banco.autor_del_ultimo_commit(), "usuario (web)");
}

/// El valor del campo oculto `huella` del formulario que muestra la página.
fn huella_mostrada(html: &str) -> String {
    html.split_once("<input type=\"hidden\" name=\"huella\" value=\"")
        .unwrap_or_else(|| panic!("el formulario no manda la huella de lo que muestra:\n{html}"))
        .1
        .split_once('"')
        .unwrap()
        .0
        .to_owned()
}

#[tokio::test]
async fn marcar_ficha_revisada() {
    let banco = Banco::nuevo();
    banco.estado.biblioteca.guardar_ficha(PROYECTO, "# Ficha del piloto\n\nEstado actual.\n", "Biblioteca").unwrap();
    let uri = "/p/atlas/revision/ficha";

    let (_, html) = banco.get("/p/atlas").await;
    assert!(html.contains("Revisión de la ficha: <span class=\"estado\">Sin revisar</span>"), "{html}");
    assert!(html.contains("<form method=\"post\" action=\"/p/atlas/revision/ficha\">"));
    assert!(html.contains(">Marcar la ficha como revisada</button>"));
    // El formulario manda la huella del texto de la ficha que esta página mostró.
    let huella = huella_mostrada(&html);
    assert_eq!(huella, alejandria::documento::huella("# Ficha del piloto\n\nEstado actual.\n"));
    let formulario = format!("huella={huella}");

    let host_local = format!("127.0.0.1:{}", banco.puerto);
    let sin_origen = banco.post(uri, &[("host", &host_local)], &formulario).await;
    assert_eq!(sin_origen.estado, 403);
    assert!(banco.estado.biblioteca.leer_revision(PROYECTO).unwrap().ficha_revisada_hash.is_none());

    let respuesta = banco.post_local(uri, &formulario).await;

    assert_eq!(respuesta.estado, 303);
    assert_eq!(respuesta.ubicacion.as_deref(), Some("/p/atlas"));
    assert_eq!(banco.autor_del_ultimo_commit(), "usuario (web)");
    let ficha = banco.estado.biblioteca.leer_ficha(PROYECTO).unwrap().unwrap();
    assert_eq!(
        banco.estado.biblioteca.leer_revision(PROYECTO).unwrap().ficha_revisada_hash,
        Some(alejandria::documento::huella(&ficha)),
    );
    let (_, html) = banco.get("/p/atlas").await;
    assert!(html.contains("Revisión de la ficha: <span class=\"estado\">Revisada</span>"), "{html}");
    assert!(!html.contains("Marcar la ficha como revisada"));

    // Si la ficha cambia después, vuelve a quedar sin revisar.
    banco.estado.biblioteca.guardar_ficha(PROYECTO, "# Ficha del piloto\n\nEstado nuevo.\n", "Biblioteca").unwrap();
    let (_, html) = banco.get("/p/atlas").await;
    assert!(html.contains("Revisión de la ficha: <span class=\"estado\">Sin revisar</span>"), "{html}");
    assert!(html.contains(">Marcar la ficha como revisada</button>"));
}

/// Una página que se quedó abierta mientras la ficha cambiaba no puede dar por revisado un texto
/// que la persona nunca vio.
#[tokio::test]
async fn ficha_cambiada_despues_de_mostrarse_no_se_marca_revisada() {
    let banco = Banco::nuevo();
    banco.estado.biblioteca.guardar_ficha(PROYECTO, "# Ficha del piloto\n\nEstado viejo.\n", "Biblioteca").unwrap();
    let uri = "/p/atlas/revision/ficha";
    let (_, html) = banco.get("/p/atlas").await;
    let vieja = huella_mostrada(&html);

    // La ficha cambia con la página aún abierta.
    banco.estado.biblioteca.guardar_ficha(PROYECTO, "# Ficha del piloto\n\nEstado nuevo.\n", "Biblioteca").unwrap();
    let commits = banco.commits();

    for formulario in [format!("huella={vieja}"), "huella=".into(), "otro=1".into(), String::new()] {
        let respuesta = banco.post_local(uri, &formulario).await;
        assert_eq!(respuesta.estado, 303, "{formulario}");
        assert_eq!(respuesta.ubicacion.as_deref(), Some("/p/atlas"), "{formulario}");
        assert!(
            banco.estado.biblioteca.leer_revision(PROYECTO).unwrap().ficha_revisada_hash.is_none(),
            "{formulario}",
        );
        assert_eq!(banco.commits(), commits, "{formulario} no debe escribir");
    }
    // La página sigue mostrando la ficha sin revisar, con la huella del texto nuevo.
    let (_, html) = banco.get("/p/atlas").await;
    assert!(html.contains("Revisión de la ficha: <span class=\"estado\">Sin revisar</span>"), "{html}");
    let actual = huella_mostrada(&html);
    assert_ne!(actual, vieja);
    assert_eq!(actual, alejandria::documento::huella("# Ficha del piloto\n\nEstado nuevo.\n"));

    // Con la huella de lo que se muestra ahora, sí se marca.
    let respuesta = banco.post_local(uri, &format!("huella={actual}")).await;
    assert_eq!(respuesta.estado, 303);
    assert_eq!(banco.autor_del_ultimo_commit(), "usuario (web)");
    let (_, html) = banco.get("/p/atlas").await;
    assert!(html.contains("Revisión de la ficha: <span class=\"estado\">Revisada</span>"), "{html}");
}

#[tokio::test]
async fn sin_ficha_no_hay_nada_que_revisar() {
    let banco = Banco::nuevo();

    let (_, html) = banco.get("/p/atlas").await;
    assert!(!html.contains("Revisión de la ficha"), "{html}");
    assert!(!html.contains("/p/atlas/revision/ficha"));

    let commits = banco.commits();
    let respuesta = banco.post_local("/p/atlas/revision/ficha", "").await;
    assert_eq!(respuesta.estado, 400);
    assert_eq!(banco.commits(), commits);
}

#[tokio::test]
async fn pagina_de_componente() {
    let banco = Banco::nuevo();
    guardar_pagina(&banco, &pagina("motor"), "El motor decide los turnos.\n[fuente: conv:codex:s1#m3]");

    let (estado, html) = banco.get("/p/atlas/componente/motor").await;

    assert_eq!(estado, 200);
    assert!(html.contains("<h1>motor</h1>"), "{html}");
    assert!(html.contains("El motor decide los turnos."));
    assert!(html.contains("Origen: reconstruido"));
    assert!(html.contains("Actualizada: 2026-12-03"), "{html}");
    assert!(html.contains(">Fuentes</h2>"));
    assert!(html.contains("href=\"/c/codex/s1#m3\">Mensaje 3 de la conversación s1 (codex)</a>"));
    assert!(html.contains(">Acta A-20261205-120000-a001</"));
    assert!(html.contains("href=\"/p/atlas\">Volver al proyecto</a>"));
    assert_eq!(html.matches("<h1>").count(), 1);
    for uri in ["/p/atlas/componente/ausente", "/p/ausente/componente/motor", "/p/atlas/componente/..", "/p/atlas/componente/a%2Fb", "/p/atlas/componente/x."] {
        assert_eq!(banco.get(uri).await.0, 404, "{uri}");
    }

    // El nombre de un componente puede llevar espacios o acentos.
    guardar_pagina(&banco, &pagina("interfaz web"), "La interfaz.");
    let (estado, html) = banco.get("/p/atlas/componente/interfaz%20web").await;
    assert_eq!(estado, 200);
    assert!(html.contains("<h1>interfaz web</h1>"), "{html}");
}

#[tokio::test]
async fn decisiones_separa_vigentes_y_descartadas() {
    let banco = Banco::nuevo();
    guardar_decision(&banco, &decision("D-0000b001", "Usar SQLite", EstadoDecision::Vigente, 2), "Una sola base local.");
    guardar_decision(&banco, &decision("D-0000b002", "Usar un servidor", EstadoDecision::Descartada, 3), "Pedía instalar más cosas.");
    let mut revisada = decision("D-0000b003", "Escribir en Rust", EstadoDecision::Vigente, 4);
    revisada.revisada = true;
    guardar_decision(&banco, &revisada, "Un solo ejecutable.");

    let (estado, html) = banco.get("/p/atlas/decisiones").await;

    assert_eq!(estado, 200);
    assert_eq!(html.matches("<h1>").count(), 1);
    let vigentes = seccion(&html, "decisiones-vigentes");
    assert!(vigentes.contains("<h2 id=\"decisiones-vigentes\">Vigentes (2)</h2>"), "{vigentes}");
    assert!(vigentes.contains("Usar SQLite") && vigentes.contains("Una sola base local."));
    assert!(vigentes.contains("Escribir en Rust") && !vigentes.contains("Usar un servidor"));
    assert!(vigentes.find("Escribir en Rust").unwrap() < vigentes.find("Usar SQLite").unwrap(), "la más reciente primero");
    assert!(vigentes.contains("id=\"D-0000b001\"") && vigentes.contains("D-0000b003"));
    assert!(vigentes.contains(">revisada</span>") && vigentes.contains(">sin revisar</span>"));
    assert!(vigentes.contains("href=\"/c/codex/s1#m4\">Mensaje 4 de la conversación s1 (codex)</a>"));
    let descartadas = seccion(&html, "decisiones-descartadas");
    assert!(descartadas.contains("<h2 id=\"decisiones-descartadas\">Descartadas (1)</h2>"), "{descartadas}");
    assert!(descartadas.contains("Usar un servidor") && descartadas.contains("Pedía instalar más cosas."));
    assert!(!descartadas.contains("Usar SQLite"));
    assert!(html.find("Vigentes (2)").unwrap() < html.find("Descartadas (1)").unwrap());

    let vacio = Banco::nuevo();
    let (_, html) = vacio.get("/p/atlas/decisiones").await;
    assert!(seccion(&html, "decisiones-vigentes").contains("Ninguna decisión en este estado."), "{html}");
    assert!(seccion(&html, "decisiones-descartadas").contains("Descartadas (0)"));
}

#[tokio::test]
async fn proyecto_enlaza_ideas_decisiones_y_componentes_y_marca_lo_reconstruido() {
    let banco = Banco::nuevo();
    guardar_pagina(&banco, &pagina("motor"), "Texto.");
    guardar_pagina(&banco, &pagina("indice"), "Texto.");
    guardar_pagina(&banco, &pagina("interfaz web"), "Texto.");
    banco
        .estado
        .biblioteca
        .guardar_cambio(&cambio("C-20261205-120000-a001", "codex", "Cambio rehecho", "commit:1234"), "Detalle", "escriba")
        .unwrap();
    let acta = acta(&banco, "Trabajo del día");

    let (estado, html) = banco.get("/p/atlas").await;

    assert_eq!(estado, 200);
    let historia = seccion(&html, "historia-titulo");
    assert!(historia.contains("<h2 id=\"historia-titulo\">Historia reconstruida</h2>"), "{historia}");
    assert!(historia.contains("<a href=\"/p/atlas/ideas\">Ideas</a>"));
    assert!(historia.contains("<a href=\"/p/atlas/decisiones\">Decisiones</a>"));
    assert!(historia.contains("<a href=\"/p/atlas/componente/indice\">indice</a>"));
    assert!(historia.contains("<a href=\"/p/atlas/componente/motor\">motor</a>"));
    assert!(historia.contains("<a href=\"/p/atlas/componente/interfaz%20web\">interfaz web</a>"), "{historia}");
    assert!(historia.find("indice").unwrap() < historia.find("motor").unwrap());
    let donde = seccion(&html, "donde-titulo");
    assert!(
        donde.contains("Cambio rehecho</a> <span class=\"estado\">reconstruido</span>"),
        "la marca va junto al cambio reconstruido:\n{donde}",
    );
    assert_eq!(donde.matches(">reconstruido</span>").count(), 1, "el acta no lleva la marca");
    let linea = seccion(&html, "linea-titulo");
    assert!(linea.contains("Origen: reconstruido"));
    assert!(linea.contains(&format!("Identificador: {}", acta.id)));

    let sin_paginas = Banco::nuevo();
    let (_, html) = sin_paginas.get("/p/atlas").await;
    assert!(seccion(&html, "historia-titulo").contains("Sin páginas de componentes todavía."));
}

#[tokio::test]
async fn escapa_html_en_ideas_decisiones_y_componentes() {
    let banco = Banco::nuevo();
    let hostil = "<script>alert(1)</script>";
    guardar_idea(&banco, &idea("I-0000a002", hostil, EstadoIdea::AMedias, 2), hostil);
    guardar_decision(&banco, &decision("D-0000b001", hostil, EstadoDecision::Vigente, 2), hostil);
    guardar_pagina(&banco, &pagina("motor"), hostil);

    for uri in ["/p/atlas/ideas", "/p/atlas/idea/I-0000a002", "/p/atlas/decisiones", "/p/atlas/componente/motor"] {
        let (estado, html) = banco.get(uri).await;
        assert_eq!(estado, 200, "{uri}");
        assert!(html.contains("&#60;script&#62;alert(1)&#60;/script&#62;"), "{uri}");
        assert!(!html.contains("<script"), "{uri}");
    }
}

#[tokio::test]
async fn la_busqueda_enlaza_ideas_decisiones_y_componentes() {
    let banco = Banco::nuevo();
    guardar_idea(&banco, &idea("I-0000a002", "Idea de caché", EstadoIdea::AMedias, 2), "Guardar el resultado de cada consulta.");
    guardar_decision(&banco, &decision("D-0000b001", "Decisión de caché", EstadoDecision::Vigente, 2), "Guardar el resultado en disco.");
    guardar_pagina(&banco, &pagina("motor"), "El motor guarda el resultado de cada turno.");
    guardar_pagina(&banco, &pagina("núcleo"), "El núcleo muestra el resultado final.");

    let (estado, html) = banco.get("/buscar?q=resultado").await;

    assert_eq!(estado, 200);
    for enlace in [
        "href=\"/p/atlas/idea/I-0000a002\"",
        "href=\"/p/atlas/decisiones#D-0000b001\"",
        "href=\"/p/atlas/componente/motor\"",
        "href=\"/p/atlas/componente/n%C3%BAcleo\"",
    ] {
        assert!(html.contains(enlace), "{enlace}\n{html}");
    }
    assert!(!html.contains("href=\"#resultado-"), "ningún resultado queda sin página");
}

#[tokio::test]
async fn cabeceras_de_seguridad_impiden_enmarcar_y_cachear_html() {
    let banco = Banco::nuevo();
    for (uri, espera_no_store) in [("/", true), ("/p/atlas", true), ("/estilo.css", false)] {
        let respuesta = ruta_web(banco.estado.clone())
            .oneshot(
                axum::http::Request::builder()
                    .uri(uri)
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(respuesta.status().as_u16(), 200, "{uri}");
        let cabeceras = respuesta.headers();
        assert_eq!(
            cabeceras.get("x-frame-options").and_then(|v| v.to_str().ok()),
            Some("DENY"),
            "{uri}"
        );
        let csp = cabeceras
            .get("content-security-policy")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(csp.contains("frame-ancestors 'none'"), "{uri}: {csp}");
        assert!(csp.contains("form-action 'self'"), "{uri}: {csp}");
        assert_eq!(
            cabeceras.get("x-content-type-options").and_then(|v| v.to_str().ok()),
            Some("nosniff"),
            "{uri}"
        );
        assert_eq!(
            cabeceras.get("referrer-policy").and_then(|v| v.to_str().ok()),
            Some("same-origin"),
            "{uri}"
        );
        let cache = cabeceras.get("cache-control").and_then(|v| v.to_str().ok());
        if espera_no_store {
            assert_eq!(cache, Some("no-store"), "{uri}");
        }
    }
}

#[tokio::test]
async fn selector_de_tema_alterna_claro_oscuro_y_auto_sin_js() {
    let banco = Banco::nuevo();
    let host_local = format!("127.0.0.1:{}", banco.puerto);
    let origen_local = format!("http://{host_local}");

    // Exige origen local (protección CSRF igual que el resto de formularios POST).
    let sin_origen = banco.post("/tema", &[("host", &host_local)], "tema=oscuro&volver=/p/atlas").await;
    assert_eq!(sin_origen.estado, 403);

    // Tema inválido devuelve 400.
    let invalido = banco.post_local("/tema", "tema=neon&volver=/p/atlas").await;
    assert_eq!(invalido.estado, 400);

    // Cambiar a oscuro devuelve cookie HttpOnly SameSite=Lax y conserva la ruta de retorno con filtros.
    let peticion = axum::http::Request::builder()
        .method("POST")
        .uri("/tema")
        .header("host", &host_local)
        .header("origin", &origen_local)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(axum::body::Body::from("tema=oscuro&volver=%2Fp%2Fatlas%3Fagente%3Dcodex"))
        .unwrap();
    let resp = ruta_web(banco.estado.clone()).oneshot(peticion).await.unwrap();
    assert_eq!(resp.status().as_u16(), 303);
    assert_eq!(
        resp.headers().get("location").and_then(|v| v.to_str().ok()),
        Some("/p/atlas?agente=codex")
    );
    let set_cookie = resp
        .headers()
        .get("set-cookie")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(set_cookie.contains("alejandria_tema=oscuro"), "{set_cookie}");
    assert!(set_cookie.contains("SameSite=Lax"), "{set_cookie}");
    assert!(set_cookie.contains("HttpOnly"), "{set_cookie}");

    // Destinos externos o inseguros caen de vuelta a "/".
    for destino in ["//otro.example", "https://otro.example", "/tema"] {
        let r = banco
            .post_local("/tema", &format!("tema=claro&volver={destino}"))
            .await;
        assert_eq!(r.estado, 303, "{destino}");
        assert_eq!(r.ubicacion.as_deref(), Some("/"), "{destino}");
    }

    // Al pedir una página con la cookie, se inyecta data-tema, aria-pressed y ruta de retorno sin JS.
    for (tema, esperado_attr) in [("oscuro", "data-tema=\"oscuro\""), ("claro", "data-tema=\"claro\"")] {
        let req = axum::http::Request::builder()
            .uri("/p/atlas?agente=codex")
            .header("cookie", format!("alejandria_tema={tema}"))
            .body(axum::body::Body::empty())
            .unwrap();
        let resp = ruta_web(banco.estado.clone()).oneshot(req).await.unwrap();
        assert_eq!(resp.status().as_u16(), 200);
        let html = String::from_utf8(
            axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap().to_vec(),
        )
        .unwrap();
        assert!(html.contains(&format!("<html lang=\"es\" {esperado_attr}>")), "{html}");
        assert!(html.contains(&format!(
            "value=\"{tema}\" class=\"tema-opcion tema-{tema}\" aria-pressed=\"true\""
        )));
        assert!(html.contains("name=\"volver\" value=\"/p/atlas?agente=codex\""));
        assert!(!html.contains("<script"));
    }

    // Volver a auto borra la cookie con Max-Age=0.
    let req_auto = axum::http::Request::builder()
        .method("POST")
        .uri("/tema")
        .header("host", &host_local)
        .header("origin", &origen_local)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(axum::body::Body::from("tema=auto&volver=/p/atlas"))
        .unwrap();
    let resp_auto = ruta_web(banco.estado.clone()).oneshot(req_auto).await.unwrap();
    assert_eq!(resp_auto.status().as_u16(), 303);
    let clear_cookie = resp_auto
        .headers()
        .get("set-cookie")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(clear_cookie.contains("Max-Age=0"), "{clear_cookie}");
}

struct VariableWeb(&'static str);

impl VariableWeb {
    fn definir(nombre: &'static str, valor: &str) -> Self {
        unsafe {
            std::env::set_var(nombre, valor);
        }
        Self(nombre)
    }
}

impl Drop for VariableWeb {
    fn drop(&mut self) {
        unsafe {
            std::env::remove_var(self.0);
        }
    }
}

#[tokio::test]
async fn escriba_web_muestra_perfiles_cambia_en_caliente_y_no_filtra_secretos() {
    let banco = Banco::nuevo();

    // Sin selector conectado, GET /escriba responde 200 con guía sin configurar y CSP estricta.
    let (estado_sin, html_sin) = banco.get("/escriba").await;
    assert_eq!(estado_sin, 200);
    assert!(html_sin.contains("El escriba no está configurado todavía"), "{html_sin}");
    assert!(!html_sin.contains("<script"));

    // Con selector multiperfil y secreto en variable de entorno, nunca filtra la clave real.
    let secreto = "sk-SECRETO-NO-EXPONER-WEB-987654321";
    let _guard = VariableWeb::definir("ALEJANDRIA_WEB_KEY_PRUEBA", secreto);
    let ruta_config = banco._temporal.path().join("alejandria.toml");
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
        perfil_activo = "openai_demo"
        [escriba.perfiles.openai_demo]
        tipo = "openai"
        etiqueta = "OpenAI Demo"
        modelo = "gpt-4o-mini"
        api_key_env = "ALEJANDRIA_WEB_KEY_PRUEBA"
        [escriba.perfiles.ollama_demo]
        tipo = "openai"
        etiqueta = "Ollama Demo"
        modelo = "qwen2.5-coder:7b"
        url_base = "http://127.0.0.1:11434/v1"
        "#,
    )
    .unwrap();
    let config = Config::cargar(&ruta_config).unwrap();
    let selector = Arc::new(
        SelectorProveedor::desde_config(&config, banco._temporal.path(), banco._temporal.path())
            .unwrap(),
    );
    let router = ruta_web_con_selector(banco.estado.clone(), Some(Arc::clone(&selector)));

    let resp = router
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .uri("/escriba")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    assert_eq!(
        resp.headers()
            .get("content-security-policy")
            .and_then(|v| v.to_str().ok()),
        Some(
            "default-src 'none'; style-src 'self'; img-src 'self' data:; form-action 'self'; frame-ancestors 'none'; base-uri 'self'"
        )
    );
    let html = String::from_utf8(
        axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(html.contains("OpenAI Demo"), "{html}");
    assert!(html.contains("Ollama Demo"), "{html}");
    assert!(html.contains("ALEJANDRIA_WEB_KEY_PRUEBA lista"), "{html}");
    assert!(!html.contains(secreto), "la web no debe exponer jamás el secreto");
    assert!(!html.contains("<script"));

    let host_local = format!("127.0.0.1:{}", banco.puerto);
    let origen_local = format!("http://127.0.0.1:{}", banco.puerto);

    // Rechaza POST sin Origin local (403).
    let sin_origen = banco
        .enviar(
            router.clone(),
            "/escriba/perfil",
            &[("host", &host_local)],
            "perfil=ollama_demo",
        )
        .await;
    assert_eq!(sin_origen.estado, 403);

    // Rechaza perfil inexistente (400).
    let invalido = banco
        .enviar(
            router.clone(),
            "/escriba/perfil",
            &[("host", &host_local), ("origin", &origen_local)],
            "perfil=no_existe",
        )
        .await;
    assert_eq!(invalido.estado, 400);

    // Cambia al perfil ollama_demo con origen local (303 -> /escriba).
    let cambio = banco
        .enviar(
            router.clone(),
            "/escriba/perfil",
            &[("host", &host_local), ("origin", &origen_local)],
            "perfil=ollama_demo",
        )
        .await;
    assert_eq!(cambio.estado, 303);
    assert_eq!(cambio.ubicacion.as_deref(), Some("/escriba"));
    assert_eq!(selector.perfil_activo().as_deref(), Some("ollama_demo"));

    // La recarga de /escriba refleja el nuevo perfil activo.
    let resp_despues = router
        .oneshot(
            axum::http::Request::builder()
                .uri("/escriba")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let html_despues = String::from_utf8(
        axum::body::to_bytes(resp_despues.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(html_despues.contains("ollama_demo · openai"), "{html_despues}");
}

#[tokio::test]
async fn idioma_web_cambia_en_caliente_y_traduce_rutas() {
    let banco = Banco::nuevo();
    let host_local = format!("127.0.0.1:{}", banco.puerto);
    let origen_local = format!("http://127.0.0.1:{}", banco.puerto);

    let sin_origen = banco
        .post("/idioma", &[("host", &host_local)], "idioma=en&volver=/buscar")
        .await;
    assert_eq!(sin_origen.estado, 403);

    let invalido = banco.post_local("/idioma", "idioma=fr&volver=/buscar").await;
    assert_eq!(invalido.estado, 400);

    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/idioma")
        .header("host", &host_local)
        .header("origin", &origen_local)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(axum::body::Body::from("idioma=en&volver=%2Fbuscar%3Fq%3Datlas"))
        .unwrap();
    let resp = ruta_web(banco.estado.clone()).oneshot(req).await.unwrap();
    assert_eq!(resp.status().as_u16(), 303);
    assert_eq!(
        resp.headers().get("location").and_then(|v| v.to_str().ok()),
        Some("/buscar?q=atlas")
    );
    let set_cookie = resp
        .headers()
        .get("set-cookie")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(set_cookie.contains("alejandria_idioma=en"), "{set_cookie}");
    assert!(set_cookie.contains("HttpOnly"), "{set_cookie}");

    for (uri, esperado) in [
        ("/", "Project shelf"),
        ("/buscar", "Search library"),
        ("/escriba", "Scribe and models"),
    ] {
        let req = axum::http::Request::builder()
            .uri(uri)
            .header("cookie", "alejandria_idioma=en")
            .body(axum::body::Body::empty())
            .unwrap();
        let resp = ruta_web(banco.estado.clone()).oneshot(req).await.unwrap();
        assert_eq!(resp.status().as_u16(), 200);
        let html = String::from_utf8(
            axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(html.contains("<html lang=\"en\""), "{uri}: {html}");
        assert!(html.contains("Skip to content"), "{uri}: {html}");
        assert!(html.contains(esperado), "{uri}: {html}");
    }

    // Sin cookie, ruta_web_con_opciones con Idioma::En arranca en inglés por defecto.
    let resp_defecto = ruta_web_con_opciones(banco.estado.clone(), None, Idioma::En)
        .oneshot(
            axum::http::Request::builder()
                .uri("/")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let html_defecto = String::from_utf8(
        axum::body::to_bytes(resp_defecto.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(html_defecto.contains("Project shelf"), "{html_defecto}");
}

#[tokio::test]
async fn escriba_web_prueba_modelo_y_reintenta_trabajos_fallidos() {
    use axum::Router;
    use axum::routing::post as post_route;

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
            let app = Router::new().route(
                "/v1/chat/completions",
                post_route(|| async {
                    axum::Json(serde_json::json!({
                        "choices": [{"message": {"content": "OK verificado"}}],
                        "usage": {"prompt_tokens": 5, "completion_tokens": 2}
                    }))
                }),
            );
            let _ = axum::serve(listener, app).await;
        });
    });
    let dir_mock = rx.recv().unwrap();

    let banco = Banco::nuevo();
    let ruta_config = banco._temporal.path().join("alejandria.toml");
    fs::write(
        &ruta_config,
        format!(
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
            [escriba.perfiles.mock]
            tipo = "openai"
            etiqueta = "Mock Local"
            modelo = "gpt-test"
            url_base = "http://{dir_mock}/v1"
            "#
        ),
    )
    .unwrap();
    let config = Config::cargar(&ruta_config).unwrap();
    let selector = Arc::new(
        SelectorProveedor::desde_config(&config, banco._temporal.path(), banco._temporal.path())
            .unwrap(),
    );

    // Dejar un trabajo en error en la cola para comprobar el panel y su reintento web.
    banco
        .estado
        .indice
        .asegurar_trabajo_acta(PROYECTO, "A-20261213-120000-a001")
        .unwrap();
    let trabajo = banco
        .estado
        .indice
        .tomar_trabajo(Utc::now() + chrono::Duration::seconds(1))
        .unwrap()
        .unwrap();
    banco
        .estado
        .indice
        .fallar_trabajo(trabajo.id, "fallo simulado en escriba", None)
        .unwrap();

    let router = ruta_web_con_selector(banco.estado.clone(), Some(selector));
    let host_local = format!("127.0.0.1:{}", banco.puerto);
    let origen_local = format!("http://127.0.0.1:{}", banco.puerto);

    let probar_sin_origen = banco
        .enviar(
            router.clone(),
            "/escriba/probar",
            &[("host", &host_local)],
            "perfil=mock",
        )
        .await;
    assert_eq!(probar_sin_origen.estado, 403);

    let probar_ok = banco
        .enviar(
            router.clone(),
            "/escriba/probar",
            &[("host", &host_local), ("origin", &origen_local)],
            "perfil=mock",
        )
        .await;
    assert_eq!(probar_ok.estado, 303);
    assert_eq!(probar_ok.ubicacion.as_deref(), Some("/escriba"));

    let reintentar_sin_origen = banco
        .enviar(
            router.clone(),
            "/escriba/reintentar",
            &[("host", &host_local)],
            "objetivo=todos",
        )
        .await;
    assert_eq!(reintentar_sin_origen.estado, 403);

    let resp_antes = router
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .uri("/escriba")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let html_antes = String::from_utf8(
        axum::body::to_bytes(resp_antes.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(html_antes.contains("OK verificado"), "{html_antes}");
    assert!(html_antes.contains("A-20261213-120000-a001"), "{html_antes}");
    assert!(html_antes.contains("fallo simulado en escriba"), "{html_antes}");

    let reintentar_ok = banco
        .enviar(
            router.clone(),
            "/escriba/reintentar",
            &[("host", &host_local), ("origin", &origen_local)],
            "objetivo=todos",
        )
        .await;
    assert_eq!(reintentar_ok.estado, 303);
    assert_eq!(reintentar_ok.ubicacion.as_deref(), Some("/escriba"));
    assert!(banco.estado.indice.trabajos_con_error(None).unwrap().is_empty());

    let resp_despues = router
        .oneshot(
            axum::http::Request::builder()
                .uri("/escriba")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let html_despues = String::from_utf8(
        axum::body::to_bytes(resp_despues.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(
        html_despues.contains("No hay trabajos con error en la cola."),
        "{html_despues}"
    );
}

#[tokio::test]
async fn vistas_de_detalle_y_errores_se_traducen_en_modo_en() {
    let banco = Banco::nuevo();
    banco
        .estado
        .biblioteca
        .guardar_ficha(PROYECTO, "## What it is\n\nAtlas card.", "escriba")
        .unwrap();
    let c = cambio("C-20261205-120000-a001", "codex", "Entry title", "conv:codex:s1#m1");
    banco.estado.biblioteca.guardar_cambio(&c, "Change body.", "escriba").unwrap();
    guardar_idea(&banco, &idea("I-0000a001", "Idea uno", EstadoIdea::AMedias, 2), "Idea body.");
    guardar_decision(
        &banco,
        &decision("D-0000b001", "Decision uno", EstadoDecision::Vigente, 2),
        "Decision body.",
    );
    guardar_pagina(&banco, &pagina("motor"), "Engine notes.");
    let copia = Conversacion {
        herramienta: "codex".into(),
        sesion: "s1".into(),
        cwd: "D:/Atlas".into(),
        rama: Some("main".into()),
        modelo: Some("gpt-5".into()),
        inicio: dia(1),
        fin: dia(1),
        mensajes: vec![Mensaje {
            n: 1,
            rol: Rol::Usuario,
            fecha: dia(1),
            texto: "Hello".into(),
        }],
        ediciones: Vec::new(),
        pruebas: Vec::new(),
        tokens: None,
        reconocidos: Default::default(),
        no_reconocidos: Default::default(),
    };
    let dir_copias = banco.estado.biblioteca.raiz().join("atlas/conversaciones");
    let (_, doc_conv) = guardar_copia(&copia, PROYECTO, &banco.estado.filtro, &dir_copias).unwrap();
    banco.estado.indice.indexar(&doc_conv).unwrap();

    let router = ruta_web_con_opciones(banco.estado.clone(), None, Idioma::En);
    for (uri, esperado_status, fragmentos) in [
        (
            "/p/atlas",
            200,
            vec!["Back to shelf", "Rebuilt history", "Where we left off", "View full card", "Timeline"],
        ),
        ("/p/atlas/ficha", 200, vec!["Back to project", "Full card"]),
        ("/p/atlas/ideas", 200, vec!["Back to project", "Half-done", "unreviewed"]),
        (
            "/p/atlas/idea/I-0000a001",
            200,
            vec!["Back to ideas board", "Current status", "Save status", "Mark as reviewed"],
        ),
        ("/p/atlas/decisiones", 200, vec!["Back to project", "Active", "Discarded"]),
        (
            "/p/atlas/componente/motor",
            200,
            vec!["Component page", "What is known about this component", "Sources"],
        ),
        (
            "/e/atlas/C-20261205-120000-a001",
            200,
            vec!["Back to project", "What was done", "Why", "Verification", "Pending", "Files"],
        ),
        ("/c/codex/s1", 200, vec!["Back to shelf", "Tool: codex", "Session: s1"]),
        (
            "/ruta-que-no-existe",
            404,
            vec!["Not found", "The requested page was not found.", "Back to shelf"],
        ),
    ] {
        let resp = router
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri(uri)
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), esperado_status, "{uri}");
        let html = String::from_utf8(
            axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(html.contains("<html lang=\"en\""), "{uri}: {html}");
        for fragmento in fragmentos {
            assert!(html.contains(fragmento), "{uri} falta `{fragmento}`:\n{html}");
        }
    }
}

#[tokio::test]
async fn escriba_web_cambia_idioma_escriba_en_caliente() {
    let banco = Banco::nuevo();
    let ruta_config = banco._temporal.path().join("alejandria.toml");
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
        [escriba.perfiles.demo]
        tipo = "openai"
        modelo = "gpt-4o-mini"
        url_base = "http://127.0.0.1:11434/v1"
        "#,
    )
    .unwrap();
    let config = Config::cargar(&ruta_config).unwrap();
    let selector = Arc::new(
        SelectorProveedor::desde_config(&config, banco._temporal.path(), banco._temporal.path())
            .unwrap(),
    );
    assert_eq!(selector.idioma_escriba(), Idioma::Es);

    let router = ruta_web_con_selector(banco.estado.clone(), Some(Arc::clone(&selector)));
    let host_local = format!("127.0.0.1:{}", banco.puerto);
    let origen_local = format!("http://127.0.0.1:{}", banco.puerto);

    let sin_origen = banco
        .enviar(
            router.clone(),
            "/escriba/idioma",
            &[("host", &host_local)],
            "idioma=en",
        )
        .await;
    assert_eq!(sin_origen.estado, 403);

    let invalido = banco
        .enviar(
            router.clone(),
            "/escriba/idioma",
            &[("host", &host_local), ("origin", &origen_local)],
            "idioma=fr",
        )
        .await;
    assert_eq!(invalido.estado, 400);

    let cambio = banco
        .enviar(
            router.clone(),
            "/escriba/idioma",
            &[("host", &host_local), ("origin", &origen_local)],
            "idioma=en",
        )
        .await;
    assert_eq!(cambio.estado, 303);
    assert_eq!(cambio.ubicacion.as_deref(), Some("/escriba"));
    assert_eq!(selector.idioma_escriba(), Idioma::En);

    let resp = router
        .oneshot(
            axum::http::Request::builder()
                .uri("/escriba")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let html = String::from_utf8(
        axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(html.contains("action=\"/escriba/idioma\""), "{html}");
    assert!(
        html.contains("name=\"idioma\" value=\"en\" class=\"tema-opcion btn-primario\" aria-pressed=\"true\""),
        "{html}"
    );
}

#[tokio::test]
async fn escriba_y_proyecto_muestran_progreso_de_reconstruccion_en_ambos_idiomas() {
    let banco = Banco::nuevo();
    let router = ruta_web(banco.estado.clone());
    let host_local = format!("127.0.0.1:{}", banco.puerto);
    let origen_local = format!("http://127.0.0.1:{}", banco.puerto);

    // Sin reconstrucción aprobada: /p/atlas y /escriba no muestran tarjetas de reconstrucción.
    for uri in ["/p/atlas", "/escriba"] {
        let resp = router
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri(uri)
                    .header("cookie", "alejandria_idioma=en")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let html = String::from_utf8(
            axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(!html.contains("reconstruccion-progreso"), "{uri}: {html}");
    }

    // Indexa un documento para poder estimar y aprobar la reconstrucción de `atlas`.
    banco
        .estado
        .indice
        .indexar(&DocIndexado {
            id: "doc:README.md".into(),
            proyecto: PROYECTO.into(),
            tipo: TipoDoc::DocProyecto,
            titulo: "README".into(),
            cuerpo: "# Atlas\nDocumentación inicial".into(),
            ruta: "README.md".into(),
            fecha: "2026-12-05T12:00:00Z".into(),
            agente: None,
        })
        .unwrap();

    let proyecto = cargar_proyectos(banco.estado.biblioteca.raiz())
        .unwrap()
        .into_iter()
        .find(|p| p.slug == PROYECTO)
        .unwrap();
    let datos_raiz = banco._temporal.path();
    reconstruccion::estimar(
        &banco.estado.indice,
        banco.estado.biblioteca.raiz(),
        &proyecto,
        datos_raiz,
        Utc::now(),
    )
    .unwrap();
    reconstruccion::aprobar(&banco.estado.indice, &proyecto, datos_raiz, 250_000, Utc::now())
        .unwrap();

    // Omitimos L0001 por validación y dejamos un segundo trabajo detenido en error.
    let lote_omitido = banco.estado.indice.tomar_trabajo(Utc::now()).unwrap().unwrap();
    banco
        .estado
        .indice
        .fallar_trabajo(lote_omitido.id, FALLO_VALIDACION, None)
        .unwrap();
    let detenido_id = banco
        .estado
        .indice
        .encolar(TipoTrabajo::ReconstruirLectura, PROYECTO, "L0002")
        .unwrap();
    let detenido = banco.estado.indice.tomar_trabajo(Utc::now()).unwrap().unwrap();
    assert_eq!(detenido.id, detenido_id);
    banco
        .estado
        .indice
        .fallar_trabajo(detenido.id, "timeout del proveedor", None)
        .unwrap();

    // Vista EN en /escriba y /p/atlas.
    let resp_escriba_en = router
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .uri("/escriba")
                .header("cookie", "alejandria_idioma=en")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let html_escriba_en = String::from_utf8(
        axum::body::to_bytes(resp_escriba_en.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(html_escriba_en.contains("Reconstructions"), "{html_escriba_en}");
    assert!(html_escriba_en.contains("Paused"), "{html_escriba_en}");
    assert!(html_escriba_en.contains("Batches 0/1"), "{html_escriba_en}");
    assert!(html_escriba_en.contains("250000"), "{html_escriba_en}");
    assert!(html_escriba_en.contains("Retry paused"), "{html_escriba_en}");
    assert!(html_escriba_en.contains(&lote_omitido.objetivo), "{html_escriba_en}");

    let resp_proy_en = router
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .uri("/p/atlas")
                .header("cookie", "alejandria_idioma=en")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let html_proy_en = String::from_utf8(
        axum::body::to_bytes(resp_proy_en.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(html_proy_en.contains("Reconstruction"), "{html_proy_en}");
    assert!(html_proy_en.contains("reconstruccion-progreso"), "{html_proy_en}");
    assert!(html_proy_en.contains("Retry paused (1)"), "{html_proy_en}");

    // Vista ES en /p/atlas.
    let resp_proy_es = router
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .uri("/p/atlas")
                .header("cookie", "alejandria_idioma=es")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let html_proy_es = String::from_utf8(
        axum::body::to_bytes(resp_proy_es.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(html_proy_es.contains("Reconstrucción"), "{html_proy_es}");
    assert!(html_proy_es.contains("Reintentar detenidos (1)"), "{html_proy_es}");

    // Reintentar desde /p/atlas redirige de vuelta a /p/atlas y despeja detenidos/omitidos.
    let reintento = banco
        .enviar(
            router.clone(),
            "/escriba/reintentar",
            &[("host", &host_local), ("origin", &origen_local)],
            "objetivo=todos&proyecto=atlas&volver=%2Fp%2Fatlas",
        )
        .await;
    assert_eq!(reintento.estado, 303);
    assert_eq!(reintento.ubicacion.as_deref(), Some("/p/atlas"));

    let resp_tras = router
        .oneshot(
            axum::http::Request::builder()
                .uri("/p/atlas")
                .header("cookie", "alejandria_idioma=en")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let html_tras = String::from_utf8(
        axum::body::to_bytes(resp_tras.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(html_tras.contains("Running"), "{html_tras}");
    assert!(!html_tras.contains("Retry paused"), "{html_tras}");
}
