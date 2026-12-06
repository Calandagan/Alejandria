use std::collections::HashSet;
use std::fs;
use std::sync::Arc;

use alejandria::biblioteca::Biblioteca;
use alejandria::conversaciones::{Conversacion, Mensaje, Rol, guardar_copia};
use alejandria::indice::{DocIndexado, Indice, TipoDoc, TipoTrabajo};
use alejandria::modelo::{
    Acta, Agente, Cambio, EstadoIntegracion, Origen, Prueba, ResultadoPrueba, Ubicacion,
    Verificacion,
};
use alejandria::secretos::{Exclusiones, Filtro};
use alejandria::servicio::{herramientas::Estado, web::ruta_web};
use chrono::Utc;
use tempfile::TempDir;
use tower::ServiceExt;

const PROYECTO: &str = "atlas";

struct Banco {
    estado: Arc<Estado>,
    _temporal: TempDir,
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
    let resumen = "pasó: cargo test --test web (Una prueba correcta)";
    assert!(html.contains(resumen));
    assert!(html.contains("Revisión del launcher"));
    assert!(html.contains("Mantener el contexto"));
    let (_, html) = banco.get("/p/atlas").await;
    assert!(seccion(&html, "linea-titulo").contains(resumen));
    assert!(seccion(&html, "linea-titulo")
        .contains("Por qué: <span class=\"texto\">Mantener el contexto</span>"));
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
