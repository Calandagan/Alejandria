use alejandria::indice::{Consulta, DocIndexado, Indice, TipoDoc, TipoTrabajo, Uso};
use alejandria::modelo::{ArchivoTocado, FuenteArchivo};
use chrono::{Duration, Local, SecondsFormat, Utc};
use tempfile::{TempDir, tempdir};

const FECHA: &str = "2026-12-05T10:00:00Z";

fn indice_temporal() -> (TempDir, Indice) {
    let dir = tempdir().unwrap();
    let indice = Indice::abrir(&dir.path().join("indice.db")).unwrap();
    (dir, indice)
}

fn conversacion(id: &str, cuerpo: &str) -> DocIndexado {
    DocIndexado {
        id: id.into(),
        proyecto: "alejandria".into(),
        tipo: TipoDoc::Conversacion,
        titulo: "Ideas".into(),
        cuerpo: cuerpo.into(),
        ruta: format!("conversaciones/{id}.md"),
        fecha: FECHA.into(),
        agente: Some("codex".into()),
    }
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

#[test]
fn busca_sin_tildes_y_da_fragmento() {
    let (_dir, indice) = indice_temporal();
    indice
        .indexar(&conversacion(
            "idea",
            "idea: distribuir actualizaciones del launcher por Cloudflare R2",
        ))
        .unwrap();
    indice
        .indexar(&conversacion("parcial", "launcher alternativo"))
        .unwrap();

    let resultados = indice
        .buscar(&consulta("actualizacion launcher cloudflare"))
        .unwrap();
    assert_eq!(resultados.len(), 1);
    assert_eq!(resultados[0].id, "idea");
    assert!(resultados[0].fragmento.contains("[launcher]"));
    assert!(resultados[0].fragmento.contains("[actualizaciones]"));
}

#[test]
fn busca_con_y_sin_tildes() {
    let (_dir, indice) = indice_temporal();
    indice
        .indexar(&conversacion("acentos", "distribución ñandú"))
        .unwrap();
    indice
        .indexar(&conversacion("sin-acentos", "distribucion nandu"))
        .unwrap();

    for palabra in ["distribución", "distribucion", "ñandú", "nandu"] {
        let resultados = indice.buscar(&consulta(palabra)).unwrap();
        let mut ids: Vec<_> = resultados
            .iter()
            .map(|resultado| resultado.id.as_str())
            .collect();
        ids.sort_unstable();
        assert_eq!(ids, ["acentos", "sin-acentos"], "Consulta: {palabra}");
    }
}

#[test]
fn filtra_por_proyecto_y_tipo() {
    let (_dir, indice) = indice_temporal();
    let objetivo = conversacion("objetivo", "launcher");
    let mut otro_proyecto = conversacion("otro-proyecto", "launcher");
    otro_proyecto.proyecto = "otro".into();
    let mut otro_tipo = conversacion("otro-tipo", "launcher");
    otro_tipo.tipo = TipoDoc::DocProyecto;
    for documento in [objetivo, otro_proyecto, otro_tipo] {
        indice.indexar(&documento).unwrap();
    }

    let mut busqueda = consulta("launcher");
    busqueda.proyecto = Some("alejandria".into());
    busqueda.tipo = Some(TipoDoc::Conversacion);
    let resultados = indice.buscar(&busqueda).unwrap();
    assert_eq!(resultados.len(), 1);
    assert_eq!(resultados[0].id, "objetivo");
    assert_eq!(resultados[0].tipo, TipoDoc::Conversacion);
}

#[test]
fn consulta_con_simbolos_no_falla() {
    let (_dir, indice) = indice_temporal();
    indice
        .indexar(&conversacion("idea", "launcher por Cloudflare R2"))
        .unwrap();

    let resultados = indice.buscar(&consulta("\"launcher\" AND (r2")).unwrap();
    assert_eq!(resultados.len(), 1);
    assert_eq!(resultados[0].id, "idea");
    assert!(
        indice
            .buscar(&consulta("()\"*:+-^{}\0"))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn reintenta_con_or_y_conserva_los_filtros() {
    let (_dir, indice) = indice_temporal();
    let mut posterior = conversacion("posterior", "launcher");
    posterior.fecha = "2026-12-05T11:00:00Z".into();
    let mut anterior = conversacion("anterior", "launcher");
    anterior.fecha = "2026-12-05T09:00:00Z".into();
    let mut otro_agente = conversacion("otro-agente", "launcher");
    otro_agente.agente = Some("claude".into());
    for documento in [
        posterior,
        anterior,
        otro_agente,
        conversacion("idea", "launcher"),
    ] {
        indice.indexar(&documento).unwrap();
    }

    let mut busqueda = consulta("launcher inexistente");
    busqueda.agente = Some("codex".into());
    busqueda.desde = Some(FECHA.into());
    busqueda.hasta = Some(FECHA.into());
    let resultados = indice.buscar(&busqueda).unwrap();
    assert_eq!(resultados.len(), 1);
    assert_eq!(resultados[0].id, "idea");
    busqueda.limite = 0;
    assert!(indice.buscar(&busqueda).unwrap().is_empty());
}

#[test]
fn filtros_de_solo_fecha() {
    let (_dir, indice) = indice_temporal();
    for (id, fecha) in [
        ("anterior", "2026-12-04T23:59:59.999999999Z"),
        ("inicio", "2026-12-05T00:00:00Z"),
        ("fin", "2026-12-05T23:59:59.999999999Z"),
        ("posterior", "2026-12-06T00:00:00Z"),
    ] {
        let mut documento = conversacion(id, "launcher");
        documento.fecha = fecha.into();
        indice.indexar(&documento).unwrap();
    }

    let mut busqueda = consulta("launcher");
    busqueda.desde = Some("2026-12-05".into());
    busqueda.hasta = Some("2026-12-05".into());
    let resultados = indice.buscar(&busqueda).unwrap();
    let ids: Vec<_> = resultados
        .iter()
        .map(|resultado| resultado.id.as_str())
        .collect();
    assert_eq!(ids, ["fin", "inicio"]);
}

#[test]
fn reemplaza_y_borra_documentos_del_indice() {
    let (_dir, indice) = indice_temporal();
    let mut documento = conversacion("idea", "launcher");
    indice.indexar(&documento).unwrap();
    documento.titulo = "Distribución".into();
    documento.cuerpo = "Cloudflare R2".into();
    indice.indexar(&documento).unwrap();

    let guardado = indice.obtener("idea").unwrap().unwrap();
    assert_eq!(guardado, documento);
    assert!(indice.buscar(&consulta("launcher")).unwrap().is_empty());
    assert_eq!(indice.buscar(&consulta("cloudflare")).unwrap().len(), 1);
    indice.borrar_todo().unwrap();
    assert!(indice.obtener("idea").unwrap().is_none());
    assert!(indice.buscar(&consulta("cloudflare")).unwrap().is_empty());
}

#[test]
fn borrar_todo_limpia_historial_y_conserva_trabajos_y_lecturas() {
    let (_dir, indice) = indice_temporal();
    let ruta = "apps/panel-pc/x.py";
    let archivo = ArchivoTocado {
        ruta: ruta.into(),
        fuente: FuenteArchivo::Git,
    };
    indice
        .registrar_archivos("C-1", "alejandria", &[archivo], FECHA)
        .unwrap();
    let trabajo = indice
        .encolar(TipoTrabajo::Ficha, "alejandria", "alejandria")
        .unwrap();
    indice
        .guardar_lectura("codex", "sesion.jsonl", 10, 20)
        .unwrap();

    indice.borrar_todo().unwrap();

    assert!(indice.historial_archivo("alejandria", ruta).unwrap().is_empty());
    let pendiente = indice.tomar_trabajo(Utc::now()).unwrap().unwrap();
    assert_eq!(pendiente.id, trabajo);
    assert_eq!(
        indice.lectura("codex", "sesion.jsonl").unwrap(),
        Some((10, 20))
    );
}

#[test]
fn historial_ordenado() {
    let (_dir, indice) = indice_temporal();
    let ruta = "apps/panel-pc/x.py";
    let antiguo = ArchivoTocado {
        ruta: ruta.into(),
        fuente: FuenteArchivo::Git,
    };
    let nuevo = ArchivoTocado {
        ruta: ruta.into(),
        fuente: FuenteArchivo::Declarado,
    };
    indice
        .registrar_archivos("C-nuevo", "panel", &[nuevo], FECHA)
        .unwrap();
    for _ in 0..2 {
        indice
            .registrar_archivos(
                "C-antiguo",
                "panel",
                std::slice::from_ref(&antiguo),
                "2026-12-04T10:00:00Z",
            )
            .unwrap();
    }
    indice
        .registrar_archivos("C-otro", "otro", &[antiguo], FECHA)
        .unwrap();

    let historial = indice.historial_archivo("panel", ruta).unwrap();
    assert_eq!(historial.len(), 2);
    assert_eq!(historial[0].cambio_id, "C-nuevo");
    assert_eq!(historial[0].fuente, FuenteArchivo::Declarado);
    assert_eq!(historial[0].fecha, FECHA);
    assert_eq!(historial[1].cambio_id, "C-antiguo");
    assert_eq!(historial[1].fuente, FuenteArchivo::Git);
}

#[test]
fn compara_fechas_utc_con_distinta_precision() {
    let (_dir, indice) = indice_temporal();
    let mut posterior = conversacion("posterior", "launcher");
    posterior.fecha = "2026-12-05T10:00:00.1Z".into();
    indice
        .indexar(&conversacion("anterior", "launcher"))
        .unwrap();
    indice.indexar(&posterior).unwrap();

    let mut busqueda = consulta("launcher");
    busqueda.desde = Some("2026-12-05T10:00:00.100+00:00".into());
    let resultados = indice.buscar(&busqueda).unwrap();
    assert_eq!(resultados.len(), 1);
    assert_eq!(resultados[0].id, "posterior");

    let ruta = "apps/panel-pc/x.py";
    let archivo = ArchivoTocado {
        ruta: ruta.into(),
        fuente: FuenteArchivo::Git,
    };
    indice
        .registrar_archivos("C-anterior", "panel", std::slice::from_ref(&archivo), FECHA)
        .unwrap();
    indice
        .registrar_archivos("C-posterior", "panel", &[archivo], &posterior.fecha)
        .unwrap();
    let historial = indice.historial_archivo("panel", ruta).unwrap();
    assert_eq!(historial[0].cambio_id, "C-posterior");
}

#[test]
fn cola_reintento() {
    let (_dir, indice) = indice_temporal();
    let id = indice
        .encolar(TipoTrabajo::ProcesarActa, "alejandria", "A-idea")
        .unwrap();
    let ahora = Utc::now();
    let trabajo = indice.tomar_trabajo(ahora).unwrap().unwrap();
    assert_eq!(trabajo.id, id);
    assert_eq!(trabajo.tipo, TipoTrabajo::ProcesarActa);
    assert_eq!(trabajo.objetivo, "A-idea");
    assert_eq!(trabajo.intentos, 0);
    assert!(indice.tomar_trabajo(ahora).unwrap().is_none());

    let proximo = ahora + Duration::minutes(1);
    indice
        .fallar_trabajo(id, "El escriba no respondió", Some(proximo))
        .unwrap();
    assert!(indice.tomar_trabajo(ahora).unwrap().is_none());
    let trabajo = indice
        .tomar_trabajo(proximo + Duration::seconds(1))
        .unwrap()
        .unwrap();
    assert_eq!(trabajo.id, id);
    assert_eq!(trabajo.intentos, 1);
}

#[test]
fn toma_el_pendiente_elegible_mas_antiguo_y_lista_errores() {
    let (_dir, indice) = indice_temporal();
    let primero = indice
        .encolar(TipoTrabajo::Ficha, "alejandria", "alejandria")
        .unwrap();
    let segundo = indice.encolar(TipoTrabajo::Ficha, "otro", "otro").unwrap();
    let ahora = Utc::now();
    assert_eq!(indice.tomar_trabajo(ahora).unwrap().unwrap().id, primero);
    let proximo = ahora + Duration::seconds(1);
    indice
        .fallar_trabajo(primero, "Reintentar", Some(proximo))
        .unwrap();
    assert_eq!(indice.tomar_trabajo(ahora).unwrap().unwrap().id, segundo);
    indice
        .fallar_trabajo(segundo, "Error definitivo", None)
        .unwrap();
    assert_eq!(indice.tomar_trabajo(proximo).unwrap().unwrap().id, primero);
    assert!(indice.trabajos_con_error(Some("alejandria")).unwrap().is_empty());
    let errores = indice.trabajos_con_error(Some("otro")).unwrap();
    assert_eq!(errores.len(), 1);
    assert_eq!(errores[0].0.id, segundo);
    assert_eq!(errores[0].0.intentos, 1);
    assert_eq!(errores[0].1, "Error definitivo");
    assert_eq!(indice.trabajos_con_error(None).unwrap(), errores);
}

#[test]
fn recuperar_en_curso_devuelve_a_pendiente() {
    let (dir, indice) = indice_temporal();
    let id = indice
        .encolar(TipoTrabajo::Ficha, "alejandria", "alejandria")
        .unwrap();
    assert_eq!(indice.tomar_trabajo(Utc::now()).unwrap().unwrap().id, id);
    drop(indice);

    let indice = Indice::abrir(&dir.path().join("indice.db")).unwrap();
    assert_eq!(indice.recuperar_en_curso().unwrap(), 1);
    assert_eq!(indice.recuperar_en_curso().unwrap(), 0);
    let trabajo = indice.tomar_trabajo(Utc::now()).unwrap().unwrap();
    assert_eq!(trabajo.id, id);
    assert_eq!(trabajo.intentos, 1);
}

#[test]
fn abrir_no_toca_trabajos_en_curso() {
    let (dir, servidor) = indice_temporal();
    let id = servidor
        .encolar(TipoTrabajo::Ficha, "alejandria", "alejandria")
        .unwrap();
    let ahora = Utc::now();
    assert_eq!(servidor.tomar_trabajo(ahora).unwrap().unwrap().id, id);

    let cli = Indice::abrir(&dir.path().join("indice.db")).unwrap();
    assert!(cli.tomar_trabajo(ahora).unwrap().is_none());
    servidor
        .fallar_trabajo(id, "Error definitivo", None)
        .unwrap();
    assert_eq!(cli.trabajos_con_error(None).unwrap()[0].0.intentos, 1);
}

#[test]
fn no_termina_un_trabajo_que_no_esta_en_curso() {
    let (_dir, indice) = indice_temporal();
    let id = indice
        .encolar(TipoTrabajo::Ficha, "alejandria", "alejandria")
        .unwrap();
    let uso = Uso {
        tokens_entrada: 100,
        tokens_salida: 50,
        costo_usd: None,
    };
    assert!(indice.terminar_trabajo(id, &uso).is_err());
    assert!(indice.terminar_trabajo(id + 1, &uso).is_err());

    assert_eq!(indice.tomar_trabajo(Utc::now()).unwrap().unwrap().id, id);
    indice.terminar_trabajo(id, &uso).unwrap();
    assert!(indice.terminar_trabajo(id, &uso).is_err());
}

#[test]
fn no_falla_un_trabajo_que_no_esta_en_curso() {
    let (_dir, indice) = indice_temporal();
    let id = indice
        .encolar(TipoTrabajo::Ficha, "alejandria", "alejandria")
        .unwrap();
    assert!(indice.fallar_trabajo(id, "Error definitivo", None).is_err());
    assert!(indice.fallar_trabajo(id + 1, "Error definitivo", None).is_err());

    let trabajo = indice.tomar_trabajo(Utc::now()).unwrap().unwrap();
    assert_eq!(trabajo.id, id);
    assert_eq!(trabajo.intentos, 0);
    indice.fallar_trabajo(id, "Error definitivo", None).unwrap();
    assert!(indice.fallar_trabajo(id, "Otro error", None).is_err());
    let errores = indice.trabajos_con_error(None).unwrap();
    assert_eq!(errores[0].0.intentos, 1);
    assert_eq!(errores[0].1, "Error definitivo");
}

#[test]
fn reintentar_restablece_trabajos_con_error_por_objetivo() {
    let (_dir, indice) = indice_temporal();
    let id = indice
        .encolar(TipoTrabajo::ProcesarActa, "proyecto", "A-1")
        .unwrap();
    indice.tomar_trabajo(Utc::now()).unwrap().unwrap();
    indice.fallar_trabajo(id, "fallo", None).unwrap();

    assert_eq!(indice.reintentar_trabajos(Some("A-1")).unwrap(), 1);
    assert!(indice.trabajos_con_error(None).unwrap().is_empty());
    let trabajo = indice.tomar_trabajo(Utc::now()).unwrap().unwrap();
    assert_eq!(trabajo.id, id);
    assert_eq!(trabajo.intentos, 0);
}

#[test]
fn barrido_no_duplica_trabajos_vivos_y_respeta_errores() {
    let (_dir, indice) = indice_temporal();
    assert!(indice.asegurar_trabajo_acta("proyecto", "A-1").unwrap());
    assert!(!indice.asegurar_trabajo_acta("proyecto", "A-1").unwrap());
    let id = indice.tomar_trabajo(Utc::now()).unwrap().unwrap().id;
    indice.fallar_trabajo(id, "fallo", None).unwrap();
    assert!(!indice.asegurar_trabajo_acta("proyecto", "A-1").unwrap());
    assert_eq!(indice.reintentar_trabajos(Some("A-1")).unwrap(), 1);
    assert!(!indice.asegurar_trabajo_acta("proyecto", "A-1").unwrap());
}

#[test]
fn un_exito_elimina_avisos_de_error_del_mismo_objetivo() {
    let (_dir, indice) = indice_temporal();
    let viejo = indice
        .encolar(TipoTrabajo::ProcesarActa, "proyecto", "A-1")
        .unwrap();
    indice.tomar_trabajo(Utc::now()).unwrap().unwrap();
    indice.fallar_trabajo(viejo, "fallo", None).unwrap();
    let nuevo = indice
        .encolar(TipoTrabajo::ProcesarActa, "proyecto", "A-1")
        .unwrap();
    indice.tomar_trabajo(Utc::now()).unwrap().unwrap();
    indice.terminar_trabajo(nuevo, &Uso { tokens_entrada: 0, tokens_salida: 0, costo_usd: None }).unwrap();

    assert!(indice.trabajos_con_error(Some("proyecto")).unwrap().is_empty());
}

#[test]
fn dos_conexiones_no_toman_el_mismo_trabajo() {
    let (dir, indice) = indice_temporal();
    let segundo_indice = Indice::abrir(&dir.path().join("indice.db")).unwrap();
    let id = indice
        .encolar(TipoTrabajo::Ficha, "alejandria", "alejandria")
        .unwrap();
    let inicio = std::sync::Barrier::new(2);
    let ahora = Utc::now();

    let (primero, segundo) = std::thread::scope(|hilos| {
        let primero = hilos.spawn(|| {
            inicio.wait();
            indice.tomar_trabajo(ahora).unwrap()
        });
        inicio.wait();
        let segundo = segundo_indice.tomar_trabajo(ahora).unwrap();
        (primero.join().unwrap(), segundo)
    });

    let tomados: Vec<_> = [primero, segundo]
        .into_iter()
        .flatten()
        .map(|trabajo| trabajo.id)
        .collect();
    assert_eq!(tomados, [id]);
}

#[test]
fn uso_por_dia() {
    let (_dir, indice) = indice_temporal();
    for (objetivo, tokens_entrada, costo_usd) in [("A-1", 100, Some(0.125)), ("A-2", 50, None)] {
        let id = indice
            .encolar(TipoTrabajo::ProcesarActa, "alejandria", objetivo)
            .unwrap();
        assert_eq!(indice.tomar_trabajo(Utc::now()).unwrap().unwrap().id, id);
        indice
            .terminar_trabajo(
                id,
                &Uso {
                    tokens_entrada,
                    tokens_salida: 10,
                    costo_usd,
                },
            )
            .unwrap();
    }

    let hoy = Local::now().date_naive();
    let uso = indice.uso_del_dia(hoy).unwrap();
    assert_eq!(uso.tokens_entrada, 150);
    assert_eq!(uso.tokens_salida, 20);
    assert_eq!(uso.costo_usd, Some(0.125));
    let ayer = indice.uso_del_dia(hoy.pred_opt().unwrap()).unwrap();
    assert_eq!(ayer.tokens_entrada, 0);
    assert_eq!(ayer.tokens_salida, 0);
    assert_eq!(ayer.costo_usd, None);
}

#[test]
fn uso_por_dia_sigue_el_dia_local_y_no_el_dia_utc() {
    let (dir, indice) = indice_temporal();
    let dia = chrono::NaiveDate::from_ymd_opt(2026, 12, 5).unwrap();
    let local = |dia: chrono::NaiveDate, hora: u32| {
        dia.and_hms_opt(hora, 0, 0)
            .unwrap()
            .and_local_timezone(Local)
            .earliest()
            .unwrap()
            .with_timezone(&Utc)
    };
    let inicio = local(dia, 0);
    let fin = local(dia.succ_opt().unwrap(), 0);
    let filas = [
        (inicio - Duration::nanoseconds(1), 10_i64),
        (inicio, 20),
        (fin - Duration::nanoseconds(1), 30),
        (fin, 40),
    ];
    let id = indice.encolar(TipoTrabajo::Ficha, "alejandria", "alejandria").unwrap();
    let conexion = rusqlite::Connection::open(dir.path().join("indice.db")).unwrap();
    for (fecha, tokens) in filas {
        conexion.execute(
            "INSERT INTO uso_intentos (trabajo_id, fecha, tokens_entrada, tokens_salida, costo_usd)
             VALUES (?1, ?2, ?3, 0, NULL)",
            rusqlite::params![
                id,
                fecha.to_rfc3339_opts(SecondsFormat::Nanos, true),
                tokens,
            ],
        ).unwrap();
    }

    let uso = indice.uso_del_dia(dia).unwrap();
    assert_eq!(uso.tokens_entrada, 50);
}

#[test]
fn abrir_un_indice_anterior_conserva_el_uso_sin_duplicarlo() {
    let dir = tempdir().unwrap();
    let ruta = dir.path().join("indice.db");
    let conexion = rusqlite::Connection::open(&ruta).unwrap();
    conexion.execute_batch(
        "CREATE TABLE trabajos (
            id INTEGER PRIMARY KEY, tipo TEXT NOT NULL, proyecto TEXT NOT NULL,
            objetivo TEXT NOT NULL, estado TEXT NOT NULL, intentos INTEGER NOT NULL DEFAULT 0,
            proximo_intento TEXT, error TEXT, tokens_entrada INTEGER, tokens_salida INTEGER,
            costo_usd REAL, creado TEXT NOT NULL, terminado TEXT
        );
        INSERT INTO trabajos (tipo, proyecto, objetivo, estado, tokens_entrada, tokens_salida,
                              costo_usd, creado, terminado)
        VALUES ('ficha', 'alejandria', 'alejandria', 'terminado', 100, 12, 0.125,
                '2026-12-04T23:58:00Z', '2026-12-05T00:00:00Z');",
    ).unwrap();
    drop(conexion);
    let dia = "2026-12-05T00:00:00Z"
        .parse::<chrono::DateTime<Utc>>()
        .unwrap()
        .with_timezone(&Local)
        .date_naive();
    let esperado = Uso { tokens_entrada: 100, tokens_salida: 12, costo_usd: Some(0.125) };

    let indice = Indice::abrir(&ruta).unwrap();
    assert_eq!(indice.uso_del_dia(dia).unwrap(), esperado);
    let reabierto = Indice::abrir(&ruta).unwrap();
    assert_eq!(reabierto.uso_del_dia(dia).unwrap(), esperado);
    assert_eq!(reabierto.uso_del_dia(dia.pred_opt().unwrap()).unwrap().tokens_entrada, 0);
}

#[test]
fn lecturas_puntos_de_control() {
    let (dir, indice) = indice_temporal();
    let archivo = "sesiones/chat.jsonl";
    assert_eq!(indice.lectura("codex", archivo).unwrap(), None);
    indice.guardar_lectura("codex", archivo, 100, 200).unwrap();
    indice.guardar_lectura("claude", archivo, 110, 210).unwrap();
    indice.guardar_lectura("codex", archivo, 120, 250).unwrap();
    drop(indice);

    let indice = Indice::abrir(&dir.path().join("indice.db")).unwrap();
    assert_eq!(indice.lectura("codex", archivo).unwrap(), Some((120, 250)));
    assert_eq!(indice.lectura("claude", archivo).unwrap(), Some((110, 210)));
    assert_eq!(indice.lectura("codex", "otro.jsonl").unwrap(), None);
}

#[test]
fn abre_en_ruta_con_espacios_y_tildes() {
    let dir = tempdir().unwrap();
    let carpeta = dir.path().join("Alejandría ñ");
    std::fs::create_dir(&carpeta).unwrap();
    let ruta = carpeta.join("indice.db");
    let documento = conversacion("idea", "distribución");

    let indice = Indice::abrir(&ruta).unwrap();
    indice.indexar(&documento).unwrap();
    drop(indice);

    let indice = Indice::abrir(&ruta).unwrap();
    assert_eq!(indice.obtener("idea").unwrap(), Some(documento));
}

#[test]
fn r3_abrir_limpia_los_errores_superados_de_forma_idempotente() {
    let dir = tempfile::tempdir().unwrap();
    let ruta = dir.path().join("indice.db");
    drop(Indice::abrir(&ruta).unwrap());
    let conexion = rusqlite::Connection::open(&ruta).unwrap();
    conexion.execute_batch(
        "DROP TABLE uso_intentos;
         CREATE TABLE uso_intentos (
             trabajo_id INTEGER NOT NULL REFERENCES trabajos(id),
             fecha TEXT NOT NULL, tokens_entrada INTEGER NOT NULL,
             tokens_salida INTEGER NOT NULL, costo_usd REAL
         );
         CREATE INDEX uso_intentos_fecha ON uso_intentos(fecha);
         INSERT INTO documentos (id, proyecto, tipo, titulo, ruta, fecha)
         VALUES ('C-1', 'p', 'cambio', 'Cambio', 'cambio.md', '2026-12-05T10:00:00Z');
         INSERT INTO trabajos (tipo, proyecto, objetivo, estado, error, creado, terminado) VALUES
         ('procesar_acta', 'p', 'A-1', 'error', 'Superado', '2026-12-05T10:00:00Z', NULL),
         ('ficha', 'p', 'p', 'error', 'Superado', '2026-12-05T11:00:00Z', NULL),
         ('ficha', 'p', 'p', 'terminado', NULL, '2026-12-05T12:00:00Z', '2026-12-05T13:00:00Z'),
         ('ficha', 'p', 'p', 'error', 'Posterior', '2026-12-05T12:30:00Z', '2026-12-05T14:00:00Z'),
         ('ficha', 'otro', 'p', 'error', 'Otro proyecto', '2026-12-05T11:00:00Z', NULL);
         INSERT INTO uso_intentos VALUES (2, '2026-12-05T11:00:00Z', 5, 3, 0.5);"
    ).unwrap();
    drop(conexion);

    for _ in 0..2 {
        let indice = Indice::abrir(&ruta).unwrap();
        let errores = indice.trabajos_con_error(None).unwrap();
        let mensajes: Vec<_> = errores.iter().map(|(_, mensaje)| mensaje.as_str()).collect();
        assert_eq!(mensajes, ["Otro proyecto", "Posterior"]);
        let conexion = rusqlite::Connection::open(&ruta).unwrap();
        let uso: (Option<i64>, i64) = conexion.query_row(
            "SELECT trabajo_id, tokens_entrada FROM uso_intentos",
            [],
            |fila| Ok((fila.get(0)?, fila.get(1)?)),
        ).unwrap();
        assert_eq!(uso, (None, 5));
    }
}

#[test]
fn actas_tienen_prioridad_sobre_la_reconstruccion() {
    let (_dir, indice) = indice_temporal();
    assert!(indice.asegurar_trabajo(TipoTrabajo::ReconstruirLectura, "demo", "L0001").unwrap());
    assert!(indice.asegurar_trabajo_acta("demo", "A-1").unwrap());
    // Igual que con las actas, un trabajo vivo no se duplica.
    assert!(!indice.asegurar_trabajo(TipoTrabajo::ReconstruirLectura, "demo", "L0001").unwrap());

    let primero = indice.tomar_trabajo(Utc::now()).unwrap().unwrap();
    let segundo = indice.tomar_trabajo(Utc::now()).unwrap().unwrap();

    assert_eq!((primero.tipo, primero.objetivo.as_str()), (TipoTrabajo::ProcesarActa, "A-1"));
    assert_eq!((segundo.tipo, segundo.objetivo.as_str()), (TipoTrabajo::ReconstruirLectura, "L0001"));
    assert!(indice.tomar_trabajo(Utc::now()).unwrap().is_none());
}

#[test]
fn actualizar_componente_tiene_la_prioridad_de_las_actas() {
    let (_dir, indice) = indice_temporal();
    assert!(indice.asegurar_trabajo(TipoTrabajo::ReconstruirLectura, "demo", "L0001").unwrap());
    assert!(indice.asegurar_trabajo(TipoTrabajo::ActualizarComponente, "demo", "motor").unwrap());
    // Un trabajo vivo del mismo componente no se duplica.
    assert!(!indice.asegurar_trabajo(TipoTrabajo::ActualizarComponente, "demo", "motor").unwrap());

    let primero = indice.tomar_trabajo(Utc::now()).unwrap().unwrap();
    let segundo = indice.tomar_trabajo(Utc::now()).unwrap().unwrap();

    assert_eq!((primero.tipo, primero.objetivo.as_str()), (TipoTrabajo::ActualizarComponente, "motor"));
    assert_eq!((segundo.tipo, segundo.objetivo.as_str()), (TipoTrabajo::ReconstruirLectura, "L0001"));
}

const USO_VACIO: Uso = Uso {
    tokens_entrada: 0,
    tokens_salida: 0,
    costo_usd: None,
};

#[test]
fn tomar_trabajo_salta_lo_que_choca_con_uno_en_curso() {
    let (_dir, indice) = indice_temporal();
    let ficha = indice.encolar(TipoTrabajo::Ficha, "demo", "demo").unwrap();
    let armado_ficha = indice
        .encolar(TipoTrabajo::ReconstruirArmado, "demo", "ficha")
        .unwrap();
    let lote1 = indice
        .encolar(TipoTrabajo::ReconstruirLectura, "demo", "L0001")
        .unwrap();
    let lote2 = indice
        .encolar(TipoTrabajo::ReconstruirLectura, "demo", "L0002")
        .unwrap();

    // La ficha sale primero (las fichas van antes que la reconstrucción).
    assert_eq!(indice.tomar_trabajo(Utc::now()).unwrap().unwrap().id, ficha);
    // La ficha del armado escribe el mismo archivo que la ficha en curso: se salta. Los lotes de
    // lectura no chocan entre sí ni con la ficha, así que pueden salir a la vez.
    assert_eq!(indice.tomar_trabajo(Utc::now()).unwrap().unwrap().id, lote1);
    assert_eq!(indice.tomar_trabajo(Utc::now()).unwrap().unwrap().id, lote2);
    assert!(
        indice.tomar_trabajo(Utc::now()).unwrap().is_none(),
        "la ficha de armado choca con la ficha en curso"
    );
    // Con la ficha terminada, el armado sigue chocando con la lectura en curso: lee todos los
    // hechos, y un lote en curso todavía puede escribir los suyos.
    indice.terminar_trabajo(ficha, &USO_VACIO).unwrap();
    assert!(indice.tomar_trabajo(Utc::now()).unwrap().is_none());
    indice.terminar_trabajo(lote1, &USO_VACIO).unwrap();
    indice.terminar_trabajo(lote2, &USO_VACIO).unwrap();
    assert_eq!(
        indice.tomar_trabajo(Utc::now()).unwrap().unwrap().id,
        armado_ficha
    );
}

#[test]
fn tomar_trabajo_no_solapa_actualizar_componente_con_un_acta_ni_con_su_pagina() {
    let (_dir, indice) = indice_temporal();
    let acta = indice
        .encolar(TipoTrabajo::ProcesarActa, "demo", "A-1")
        .unwrap();
    let actualizar = indice
        .encolar(TipoTrabajo::ActualizarComponente, "demo", "motor")
        .unwrap();
    let pagina = indice
        .encolar(TipoTrabajo::ReconstruirArmado, "demo", "componente:motor")
        .unwrap();
    let otra_pagina = indice
        .encolar(TipoTrabajo::ReconstruirArmado, "demo", "componente:interfaz")
        .unwrap();

    // El acta se toma primero, por orden de creación entre los de su prioridad.
    assert_eq!(indice.tomar_trabajo(Utc::now()).unwrap().unwrap().id, acta);
    // Actualizar el componente no puede solaparse con el acta: su foto de los cambios y el
    // encolado que hace el acta se pisarían. Las páginas de otros componentes sí pueden salir.
    assert_eq!(indice.tomar_trabajo(Utc::now()).unwrap().unwrap().id, pagina);
    assert_eq!(
        indice.tomar_trabajo(Utc::now()).unwrap().unwrap().id,
        otra_pagina
    );
    assert!(indice.tomar_trabajo(Utc::now()).unwrap().is_none());
    // Terminado el acta, actualizar sigue chocando con la página de su componente en curso.
    indice.terminar_trabajo(acta, &USO_VACIO).unwrap();
    assert!(indice.tomar_trabajo(Utc::now()).unwrap().is_none());
    indice.terminar_trabajo(pagina, &USO_VACIO).unwrap();
    assert_eq!(
        indice.tomar_trabajo(Utc::now()).unwrap().unwrap().id,
        actualizar
    );
    // Otro proyecto nunca choca: sus archivos son otros.
    let acta_otra = indice
        .encolar(TipoTrabajo::ProcesarActa, "otro", "A-1")
        .unwrap();
    assert_eq!(
        indice.tomar_trabajo(Utc::now()).unwrap().unwrap().id,
        acta_otra
    );
}

#[test]
fn reabrir_con_error_y_reintentar_trabajos_aislan_proyectos() {
    let (_dir, indice) = indice_temporal();
    let alfa = indice.encolar(TipoTrabajo::ReconstruirLectura, "alfa", "L0001").unwrap();
    let beta = indice.encolar(TipoTrabajo::ReconstruirLectura, "beta", "L0001").unwrap();
    let ahora = Utc::now();
    for _ in 0..2 {
        let trabajo = indice.tomar_trabajo(ahora).unwrap().unwrap();
        indice.fallar_trabajo(trabajo.id, "Se alcanzó el presupuesto aprobado de la reconstrucción.", None).unwrap();
    }

    assert_eq!(
        indice
            .reabrir_con_error("alfa", "Se alcanzó el presupuesto aprobado de la reconstrucción.")
            .unwrap(),
        1
    );
    assert_eq!(indice.trabajos_con_error(Some("alfa")).unwrap().len(), 0);
    assert_eq!(indice.trabajos_con_error(Some("beta")).unwrap().len(), 1);
    assert_eq!(indice.tomar_trabajo(ahora).unwrap().unwrap().id, alfa);

    // `reintentar_trabajos_de` con filtro de proyecto no reabre el otro proyecto.
    indice.fallar_trabajo(alfa, "fallo alfa", None).unwrap();
    assert_eq!(indice.reintentar_trabajos_de(Some("L0001"), Some("beta")).unwrap(), 1);
    assert_eq!(indice.trabajos_con_error(Some("alfa")).unwrap().len(), 1);
    assert_eq!(indice.trabajos_con_error(Some("beta")).unwrap().len(), 0);
    assert_eq!(indice.tomar_trabajo(ahora).unwrap().unwrap().id, beta);
}

#[test]
fn chocan_evita_solapar_ficha_con_componentes_y_actualizaciones_con_ficha_o_linea() {
    let (_dir, indice) = indice_temporal();
    let ahora = Utc::now();
    let comp = indice.encolar(TipoTrabajo::ReconstruirArmado, "demo", "componente:motor").unwrap();
    let ficha = indice.encolar(TipoTrabajo::ReconstruirArmado, "demo", "ficha").unwrap();
    assert_eq!(indice.tomar_trabajo(ahora).unwrap().unwrap().id, comp);
    assert!(
        indice.tomar_trabajo(ahora).unwrap().is_none(),
        "ficha del armado no debe solaparse con componente del mismo proyecto"
    );
    indice.terminar_trabajo(comp, &USO_VACIO).unwrap();
    assert_eq!(indice.tomar_trabajo(ahora).unwrap().unwrap().id, ficha);

    let act = indice.encolar(TipoTrabajo::ActualizarComponente, "demo", "interfaz").unwrap();
    assert!(
        indice.tomar_trabajo(ahora).unwrap().is_none(),
        "ActualizarComponente no debe solaparse con el armado de la ficha"
    );
    indice.terminar_trabajo(ficha, &USO_VACIO).unwrap();
    assert_eq!(indice.tomar_trabajo(ahora).unwrap().unwrap().id, act);

    let linea = indice.encolar(TipoTrabajo::ReconstruirArmado, "demo", "linea:2026-12").unwrap();
    assert!(
        indice.tomar_trabajo(ahora).unwrap().is_none(),
        "linea del armado no debe solaparse con ActualizarComponente"
    );
    indice.terminar_trabajo(act, &USO_VACIO).unwrap();
    assert_eq!(indice.tomar_trabajo(ahora).unwrap().unwrap().id, linea);
}
