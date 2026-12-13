use crate::modelo::{ArchivoTocado, FuenteArchivo};
use anyhow::{Result, anyhow, ensure};
use chrono::{DateTime, Local, NaiveDate, NaiveTime, SecondsFormat, Utc};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, named_params, params};
use serde::de::{DeserializeOwned, IntoDeserializer};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

const ESPERA_BLOQUEO_SQLITE: Duration = Duration::from_secs(30);
const ESPERAS_PROVEEDOR_VISIBLES: u32 = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TipoDoc {
    Acta,
    Cambio,
    Ficha,
    Conversacion,
    DocProyecto,
    Idea,
    Decision,
    Componente,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocIndexado {
    pub id: String,
    pub proyecto: String,
    pub tipo: TipoDoc,
    pub titulo: String,
    pub cuerpo: String,
    pub ruta: String,
    pub fecha: String,
    pub agente: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Consulta {
    pub texto: String,
    pub proyecto: Option<String>,
    pub tipo: Option<TipoDoc>,
    pub agente: Option<String>,
    /// Límite inferior inclusivo en formato `AAAA-MM-DD` o RFC 3339 UTC.
    pub desde: Option<String>,
    /// Límite superior inclusivo en formato `AAAA-MM-DD` o RFC 3339 UTC.
    pub hasta: Option<String>,
    pub limite: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resultado {
    pub id: String,
    pub proyecto: String,
    pub tipo: TipoDoc,
    pub titulo: String,
    pub fragmento: String,
    pub fecha: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegistroArchivo {
    pub cambio_id: String,
    pub fecha: String,
    pub fuente: FuenteArchivo,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TipoTrabajo {
    ProcesarActa,
    Ficha,
    /// La pasada de lectura de un lote de la reconstrucción; el objetivo es el id del lote.
    ReconstruirLectura,
    /// Un objetivo del armado de la reconstrucción (`componente:<c>`, `ficha`, `linea:<mes>`, …).
    ReconstruirArmado,
    /// Pone al día la página de un componente con los cambios posteriores a su última
    /// actualización; el objetivo es el nombre del componente. Va con las actas, no con la
    /// reconstrucción.
    ActualizarComponente,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trabajo {
    pub id: i64,
    pub tipo: TipoTrabajo,
    pub proyecto: String,
    pub objetivo: String,
    pub intentos: u32,
    pub esperas_frescura: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Uso {
    pub tokens_entrada: u64,
    pub tokens_salida: u64,
    pub costo_usd: Option<f64>,
}

pub struct Indice {
    conexion: Mutex<Connection>,
}

impl Indice {
    pub fn abrir(ruta: &Path) -> Result<Self> {
        let mut conexion = Connection::open(ruta)?;
        // Cada componente mantiene su conexión WAL; se da margen para que terminen los commits.
        conexion.busy_timeout(ESPERA_BLOQUEO_SQLITE)?;
        conexion.pragma_update(None, "journal_mode", "WAL")?;
        let transaccion = conexion.transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaccion.execute_batch(
            "CREATE TABLE IF NOT EXISTS documentos (
                id TEXT PRIMARY KEY NOT NULL,
                proyecto TEXT NOT NULL,
                tipo TEXT NOT NULL,
                titulo TEXT NOT NULL,
                ruta TEXT NOT NULL,
                fecha TEXT NOT NULL,
                agente TEXT
            );
            CREATE VIRTUAL TABLE IF NOT EXISTS documentos_fts USING fts5(
                id UNINDEXED, titulo, cuerpo, tokenize='unicode61 remove_diacritics 2'
            );
            CREATE TABLE IF NOT EXISTS archivos_tocados (
                cambio_id TEXT NOT NULL,
                proyecto TEXT NOT NULL,
                ruta TEXT NOT NULL,
                fuente TEXT NOT NULL,
                fecha TEXT NOT NULL,
                PRIMARY KEY (proyecto, ruta, cambio_id, fuente)
            );
            CREATE TABLE IF NOT EXISTS trabajos (
                id INTEGER PRIMARY KEY,
                tipo TEXT NOT NULL,
                proyecto TEXT NOT NULL,
                objetivo TEXT NOT NULL,
                estado TEXT NOT NULL,
                intentos INTEGER NOT NULL DEFAULT 0,
                esperas_frescura INTEGER NOT NULL DEFAULT 0,
                esperas_disponibilidad INTEGER NOT NULL DEFAULT 0,
                disponibilidad_desde TEXT,
                proximo_intento TEXT,
                error TEXT,
                tokens_entrada INTEGER,
                tokens_salida INTEGER,
                costo_usd REAL,
                creado TEXT NOT NULL,
                terminado TEXT
            );
            CREATE INDEX IF NOT EXISTS trabajos_estado_creado ON trabajos(estado, creado);
            CREATE INDEX IF NOT EXISTS trabajos_terminado ON trabajos(terminado);
            CREATE TABLE IF NOT EXISTS lecturas (
                lector TEXT NOT NULL,
                archivo TEXT NOT NULL,
                mtime INTEGER NOT NULL,
                tamano INTEGER NOT NULL,
                PRIMARY KEY (lector, archivo)
            );",
        )?;
        for (columna, definicion) in [
            ("esperas_frescura", "INTEGER NOT NULL DEFAULT 0"),
            ("esperas_disponibilidad", "INTEGER NOT NULL DEFAULT 0"),
            ("disponibilidad_desde", "TEXT"),
        ] {
            let existe: bool = transaccion.query_row(
                "SELECT EXISTS (SELECT 1 FROM pragma_table_info('trabajos') WHERE name = ?1)",
                [columna],
                |fila| fila.get(0),
            )?;
            if !existe {
                transaccion.execute_batch(&format!(
                    "ALTER TABLE trabajos ADD COLUMN {columna} {definicion};"
                ))?;
            }
        }
        let existe_uso_intentos: bool = transaccion.query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'uso_intentos')",
            [],
            |fila| fila.get(0),
        )?;
        if !existe_uso_intentos {
            // El esquema anterior solo guardaba el consumo de trabajos terminados.
            transaccion.execute_batch(
                "CREATE TABLE uso_intentos (
                    trabajo_id INTEGER REFERENCES trabajos(id) ON DELETE SET NULL,
                    fecha TEXT NOT NULL,
                    tokens_entrada INTEGER NOT NULL,
                    tokens_salida INTEGER NOT NULL,
                    costo_usd REAL
                );
                CREATE INDEX uso_intentos_fecha ON uso_intentos(fecha);
                INSERT INTO uso_intentos (trabajo_id, fecha, tokens_entrada, tokens_salida, costo_usd)
                SELECT id, terminado, COALESCE(tokens_entrada, 0), COALESCE(tokens_salida, 0), costo_usd
                FROM trabajos WHERE terminado IS NOT NULL;",
            )?;
        } else {
            migrar_uso_de_trabajos_borrados(&transaccion)?;
        }
        transaccion.execute(
            "DELETE FROM trabajos AS trabajo
             WHERE trabajo.estado = 'error' AND trabajo.tipo = 'procesar_acta'
               AND substr(trabajo.objetivo, 1, 2) = 'A-'
               AND EXISTS (
                   SELECT 1 FROM documentos
                   WHERE id = 'C-' || substr(trabajo.objetivo, 3)
                     AND proyecto = trabajo.proyecto AND tipo = 'cambio'
               )",
            [],
        )?;
        borrar_errores_superados(&transaccion, None)?;
        transaccion.commit()?;
        Ok(Self {
            conexion: Mutex::new(conexion),
        })
    }

    fn conexion(&self) -> Result<MutexGuard<'_, Connection>> {
        Ok(self.conexion.lock().unwrap_or_else(|error| {
            tracing::error!("Se recuperó el mutex envenenado del índice SQLite");
            error.into_inner()
        }))
    }

    pub fn indexar(&self, d: &DocIndexado) -> Result<()> {
        let mut conexion = self.conexion()?;
        let transaccion = conexion.transaction()?;
        let fila: i64 = transaccion.query_row(
            "INSERT INTO documentos (id, proyecto, tipo, titulo, ruta, fecha, agente)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(id) DO UPDATE SET proyecto = excluded.proyecto, tipo = excluded.tipo,
                 titulo = excluded.titulo, ruta = excluded.ruta, fecha = excluded.fecha,
                 agente = excluded.agente
             RETURNING rowid",
            params![
                d.id,
                d.proyecto,
                texto_enum(&d.tipo)?,
                d.titulo,
                d.ruta,
                d.fecha,
                d.agente,
            ],
            |fila| fila.get(0),
        )?;
        // Compartir el rowid evita recorrer FTS5 al reemplazar un documento.
        transaccion.execute("DELETE FROM documentos_fts WHERE rowid = ?1", [fila])?;
        transaccion.execute(
            "INSERT INTO documentos_fts (rowid, id, titulo, cuerpo) VALUES (?1, ?2, ?3, ?4)",
            params![fila, d.id, d.titulo, d.cuerpo],
        )?;
        transaccion.commit()?;
        Ok(())
    }

    pub fn obtener(&self, id: &str) -> Result<Option<DocIndexado>> {
        Ok(self
            .conexion()?
            .query_row(
                "SELECT d.id, d.proyecto, d.tipo, d.titulo, f.cuerpo, d.ruta, d.fecha, d.agente
                 FROM documentos AS d JOIN documentos_fts AS f ON f.rowid = d.rowid
                 WHERE d.id = ?1",
                [id],
                leer_documento,
            )
            .optional()?)
    }

    /// Los documentos de los proyectos (`DocProyecto`) indexados para `proyecto`, por id.
    pub fn documentos_de_proyecto(&self, proyecto: &str) -> Result<Vec<DocIndexado>> {
        let conexion = self.conexion()?;
        let mut consulta = conexion.prepare(
            "SELECT d.id, d.proyecto, d.tipo, d.titulo, f.cuerpo, d.ruta, d.fecha, d.agente
             FROM documentos AS d JOIN documentos_fts AS f ON f.rowid = d.rowid
             WHERE d.proyecto = ?1 AND d.tipo = ?2
             ORDER BY d.id",
        )?;
        let filas = consulta.query_map(
            params![proyecto, texto_enum(&TipoDoc::DocProyecto)?],
            leer_documento,
        )?;
        Ok(filas.collect::<rusqlite::Result<_>>()?)
    }

    /// Borra un documento, su texto en FTS5 y los archivos que registró (`registrar_archivos`).
    /// Un id que no está indexado no es un error.
    pub fn borrar_documento(&self, id: &str) -> Result<()> {
        let mut conexion = self.conexion()?;
        let transaccion = conexion.transaction()?;
        transaccion.execute(
            "DELETE FROM documentos_fts WHERE rowid IN (SELECT rowid FROM documentos WHERE id = ?1)",
            [id],
        )?;
        transaccion.execute("DELETE FROM documentos WHERE id = ?1", [id])?;
        transaccion.execute("DELETE FROM archivos_tocados WHERE cambio_id = ?1", [id])?;
        transaccion.commit()?;
        Ok(())
    }

    /// Borra los documentos, su texto en FTS5 y el historial de archivos.
    pub fn borrar_todo(&self) -> Result<()> {
        let mut conexion = self.conexion()?;
        let transaccion = conexion.transaction()?;
        transaccion.execute_batch(
            "DELETE FROM documentos_fts;
             DELETE FROM documentos;
             DELETE FROM archivos_tocados;",
        )?;
        transaccion.commit()?;
        Ok(())
    }

    /// Invalida las firmas de lectura de un tipo de pasada sin tocar la cola ni otros lectores.
    pub fn borrar_lecturas(&self, lector: &str) -> Result<usize> {
        Ok(self
            .conexion()?
            .execute("DELETE FROM lecturas WHERE lector = ?1", [lector])?)
    }

    pub fn buscar(&self, c: &Consulta) -> Result<Vec<Resultado>> {
        // Las comillas se conservan dentro del término y se escapan para FTS5.
        let terminos: Vec<_> = c
            .texto
            .split(|caracter: char| !caracter.is_alphanumeric() && caracter != '"')
            .filter_map(|palabra| {
                let letras = palabra
                    .chars()
                    .filter(|caracter| caracter.is_alphanumeric())
                    .count();
                if letras == 0 {
                    return None;
                }
                let prefijo = if letras >= 3 { "*" } else { "" };
                Some(format!("\"{}\"{prefijo}", palabra.replace('"', "\"\"")))
            })
            .collect();
        if terminos.is_empty() || c.limite == 0 {
            return Ok(Vec::new());
        }

        let tipo = c.tipo.as_ref().map(texto_enum).transpose()?;
        let limite = i64::try_from(c.limite).unwrap_or(i64::MAX);
        let conexion = self.conexion()?;
        let fecha = fecha_ordenable_sql("d.fecha");
        let desde = fecha_ordenable_sql(":desde");
        let hasta = fecha_ordenable_sql(":hasta");
        let mut consulta = conexion.prepare(&format!(
            "SELECT d.id, d.proyecto, d.tipo, d.titulo,
                    snippet(documentos_fts, 2, '[', ']', '…', 12), d.fecha
             FROM documentos_fts JOIN documentos AS d ON d.rowid = documentos_fts.rowid
             WHERE documentos_fts MATCH :expresion
                AND (:proyecto IS NULL OR d.proyecto = :proyecto)
                AND (:tipo IS NULL OR d.tipo = :tipo)
                AND (:agente IS NULL OR d.agente = :agente)
                AND (:desde IS NULL OR CASE WHEN length(:desde) = 10
                    THEN substr(d.fecha, 1, 10) >= :desde ELSE {fecha} >= {desde} END)
                AND (:hasta IS NULL OR CASE WHEN length(:hasta) = 10
                    THEN substr(d.fecha, 1, 10) <= :hasta ELSE {fecha} <= {hasta} END)
             ORDER BY rank, {fecha} DESC, d.id
             LIMIT :limite",
        ))?;
        let mut buscar = |expresion: &str| -> Result<Vec<Resultado>> {
            let filas = consulta.query_map(
                named_params! {
                    ":expresion": expresion,
                    ":proyecto": c.proyecto,
                    ":tipo": tipo,
                    ":agente": c.agente,
                    ":desde": c.desde,
                    ":hasta": c.hasta,
                    ":limite": limite,
                },
                |fila| {
                    Ok(Resultado {
                        id: fila.get(0)?,
                        proyecto: fila.get(1)?,
                        tipo: leer_enum(fila, 2)?,
                        titulo: fila.get(3)?,
                        fragmento: fila.get(4)?,
                        fecha: fila.get(5)?,
                    })
                },
            )?;
            Ok(filas.collect::<rusqlite::Result<_>>()?)
        };
        let resultados = buscar(&terminos.join(" AND "))?;
        if resultados.is_empty() && terminos.len() > 1 {
            return buscar(&terminos.join(" OR "));
        }
        Ok(resultados)
    }

    pub fn registrar_archivos(
        &self,
        cambio_id: &str,
        proyecto: &str,
        archivos: &[ArchivoTocado],
        fecha: &str,
    ) -> Result<()> {
        let mut conexion = self.conexion()?;
        let transaccion = conexion.transaction()?;
        {
            let mut insertar = transaccion.prepare(
                "INSERT INTO archivos_tocados (cambio_id, proyecto, ruta, fuente, fecha)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(proyecto, ruta, cambio_id, fuente) DO UPDATE SET fecha = excluded.fecha",
            )?;
            for archivo in archivos {
                insertar.execute(params![
                    cambio_id,
                    proyecto,
                    archivo.ruta,
                    texto_enum(&archivo.fuente)?,
                    fecha,
                ])?;
            }
        }
        transaccion.commit()?;
        Ok(())
    }

    pub fn historial_archivo(&self, proyecto: &str, ruta: &str) -> Result<Vec<RegistroArchivo>> {
        let conexion = self.conexion()?;
        let fecha = fecha_ordenable_sql("fecha");
        let mut consulta = conexion.prepare(&format!(
            "SELECT cambio_id, fecha, fuente FROM archivos_tocados
             WHERE proyecto = ?1 AND ruta = ?2 COLLATE NOCASE ORDER BY {fecha} DESC, cambio_id DESC, fuente",
        ))?;
        let filas = consulta.query_map(params![proyecto, ruta], |fila| {
            Ok(RegistroArchivo {
                cambio_id: fila.get(0)?,
                fecha: fila.get(1)?,
                fuente: leer_enum(fila, 2)?,
            })
        })?;
        Ok(filas.collect::<rusqlite::Result<_>>()?)
    }

    /// El objetivo es el identificador del acta o el slug de la ficha.
    pub fn encolar(&self, tipo: TipoTrabajo, proyecto: &str, objetivo: &str) -> Result<i64> {
        let conexion = self.conexion()?;
        conexion.execute(
            "INSERT INTO trabajos (tipo, proyecto, objetivo, estado, creado)
             VALUES (?1, ?2, ?3, 'pendiente', ?4)",
            params![texto_enum(&tipo)?, proyecto, objetivo, fecha_utc(Utc::now())],
        )?;
        Ok(conexion.last_insert_rowid())
    }

    /// Crea un trabajo para un acta huérfana. Los pendientes, en curso y errores explícitos
    /// bloquean duplicados; solo `reintentar` mueve un error de vuelta a la cola.
    pub fn asegurar_trabajo_acta(&self, proyecto: &str, objetivo: &str) -> Result<bool> {
        self.asegurar_trabajo(TipoTrabajo::ProcesarActa, proyecto, objetivo)
    }

    /// Crea un trabajo si no hay otro del mismo tipo, proyecto y objetivo pendiente, en curso o
    /// en error. Devuelve `true` si lo creó.
    pub fn asegurar_trabajo(&self, tipo: TipoTrabajo, proyecto: &str, objetivo: &str) -> Result<bool> {
        let tipo = texto_enum(&tipo)?;
        let mut conexion = self.conexion()?;
        let transaccion = conexion.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existente: bool = transaccion.query_row(
            "SELECT EXISTS (SELECT 1 FROM trabajos
             WHERE tipo = ?1 AND proyecto = ?2 AND objetivo = ?3
               AND estado IN ('pendiente', 'en_curso', 'error'))",
            params![tipo, proyecto, objetivo],
            |fila| fila.get(0),
        )?;
        if existente {
            transaccion.commit()?;
            return Ok(false);
        }
        transaccion.execute(
            "INSERT INTO trabajos (tipo, proyecto, objetivo, estado, creado)
             VALUES (?1, ?2, ?3, 'pendiente', ?4)",
            params![tipo, proyecto, objetivo, fecha_utc(Utc::now())],
        )?;
        transaccion.commit()?;
        Ok(true)
    }

    /// Encola una actualización de componente si no hay ya una pendiente o en curso para ese
    /// mismo proyecto y componente. A diferencia de `asegurar_trabajo`, un fallo previo en error
    /// no bloquea futuras actualizaciones cuando llegan actas nuevas.
    pub fn encolar_actualizacion_componente(&self, proyecto: &str, componente: &str) -> Result<bool> {
        let tipo = texto_enum(&TipoTrabajo::ActualizarComponente)?;
        let mut conexion = self.conexion()?;
        let transaccion = conexion.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existente: bool = transaccion.query_row(
            "SELECT EXISTS (SELECT 1 FROM trabajos
             WHERE tipo = ?1 AND proyecto = ?2 AND objetivo = ?3
               AND estado IN ('pendiente', 'en_curso'))",
            params![tipo, proyecto, componente],
            |fila| fila.get(0),
        )?;
        if existente {
            transaccion.commit()?;
            return Ok(false);
        }
        transaccion.execute(
            "INSERT INTO trabajos (tipo, proyecto, objetivo, estado, creado)
             VALUES (?1, ?2, ?3, 'pendiente', ?4)",
            params![tipo, proyecto, componente, fecha_utc(Utc::now())],
        )?;
        transaccion.commit()?;
        Ok(true)
    }

    /// Reabre errores por id de acta o por id numérico de trabajo. Sin filtro, reabre todos.
    pub fn reintentar_trabajos(&self, objetivo: Option<&str>) -> Result<usize> {
        self.reintentar_trabajos_de(objetivo, None)
    }

    /// Reabre errores filtrando opcionalmente por objetivo/id y por proyecto.
    pub fn reintentar_trabajos_de(
        &self,
        objetivo: Option<&str>,
        proyecto: Option<&str>,
    ) -> Result<usize> {
        Ok(self.conexion()?.execute(
            "UPDATE trabajos SET estado = 'pendiente', intentos = 0, proximo_intento = NULL,
                 error = NULL, terminado = NULL, esperas_disponibilidad = 0, disponibilidad_desde = NULL
             WHERE estado = 'error'
               AND (?1 IS NULL OR objetivo = ?1 OR CAST(id AS TEXT) = ?1)
               AND (?2 IS NULL OR proyecto = ?2)",
            params![objetivo, proyecto],
        )?)
    }

    /// Si hay un trabajo de reconstrucción del proyecto en curso. `rehacer` no toca la
    /// reconstrucción mientras uno corre.
    pub fn trabajo_de_reconstruccion_en_curso(&self, proyecto: &str) -> Result<bool> {
        Ok(self.conexion()?.query_row(
            "SELECT EXISTS (SELECT 1 FROM trabajos
             WHERE proyecto = ?1 AND tipo LIKE 'reconstruir_%' AND estado = 'en_curso')",
            [proyecto],
            |fila| fila.get(0),
        )?)
    }

    /// Borra los trabajos de reconstrucción del proyecto que no terminaron (pendientes, en curso
    /// o en error): un plan rehecho no debe ejecutar objetivos del anterior.
    pub fn borrar_trabajos_de_reconstruccion(&self, proyecto: &str) -> Result<usize> {
        Ok(self.conexion()?.execute(
            "DELETE FROM trabajos
             WHERE proyecto = ?1 AND tipo LIKE 'reconstruir_%' AND estado != 'terminado'",
            [proyecto],
        )?)
    }

    /// Reabre, como `reintentar_trabajos`, los trabajos en error del proyecto cuyo error es
    /// exactamente `texto`.
    pub fn reabrir_con_error(&self, proyecto: &str, texto: &str) -> Result<usize> {
        Ok(self.conexion()?.execute(
            "UPDATE trabajos SET estado = 'pendiente', intentos = 0, proximo_intento = NULL,
                 error = NULL, terminado = NULL, esperas_disponibilidad = 0, disponibilidad_desde = NULL
             WHERE estado = 'error' AND proyecto = ?1 AND error = ?2",
            params![proyecto, texto],
        )?)
    }

    /// Toma el pendiente elegible más antiguo que no choque con ninguno de los que ya están
    /// en curso. Las actas y las fichas van antes que la reconstrucción: una reconstrucción
    /// larga no debe demorar el día a día. Un trabajo que choca se salta (no bloquea a los
    /// demás) y queda para quien quede libre cuando el que lo bloquea termine.
    pub fn tomar_trabajo(&self, ahora: DateTime<Utc>) -> Result<Option<Trabajo>> {
        let mut conexion = self.conexion()?;
        let transaccion = conexion.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let en_curso: Vec<(TipoTrabajo, String, String)> = {
            let mut consulta = transaccion.prepare(
                "SELECT tipo, proyecto, objetivo FROM trabajos WHERE estado = 'en_curso'",
            )?;
            let filas = consulta.query_map([], |fila| {
                Ok((leer_enum(fila, 0)?, fila.get(1)?, fila.get(2)?))
            })?;
            filas.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let candidatas: Vec<Trabajo> = {
            let mut consulta = transaccion.prepare(
                "SELECT id, tipo, proyecto, objetivo, intentos, esperas_frescura FROM trabajos
                 WHERE estado = 'pendiente'
                   AND (proximo_intento IS NULL OR proximo_intento <= ?1)
                 ORDER BY CASE WHEN tipo LIKE 'reconstruir_%' THEN 1 ELSE 0 END, creado, id",
            )?;
            let filas = consulta.query_map([fecha_utc(ahora)], leer_trabajo)?;
            filas.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let Some(candidata) = candidatas.into_iter().find(|candidata| {
            let suya = (candidata.tipo, candidata.proyecto.clone(), candidata.objetivo.clone());
            !en_curso.iter().any(|otro| chocan(&suya, otro))
        }) else {
            transaccion.commit()?;
            return Ok(None);
        };
        let trabajo = transaccion
            .query_row(
                "UPDATE trabajos SET estado = 'en_curso' WHERE id = ?1
                 RETURNING id, tipo, proyecto, objetivo, intentos, esperas_frescura",
                [candidata.id],
                leer_trabajo,
            )
            .optional()?;
        transaccion.commit()?;
        Ok(trabajo)
    }

    /// El servidor llama a este método al arrancar, antes de procesar la cola.
    pub fn recuperar_en_curso(&self) -> Result<usize> {
        Ok(self.conexion()?.execute(
            "UPDATE trabajos SET estado = 'pendiente', intentos = intentos + 1
             WHERE estado = 'en_curso'",
            [],
        )?)
    }

    /// Programa otra lectura de una copia obsoleta sin consumir un intento del escriba.
    pub fn diferir_trabajo_frescura(&self, id: i64, proximo: DateTime<Utc>) -> Result<()> {
        let actualizados = self.conexion()?.execute(
            "UPDATE trabajos SET estado = 'pendiente', esperas_frescura = esperas_frescura + 1,
                 proximo_intento = ?2
             WHERE id = ?1 AND estado = 'en_curso'",
            params![id, fecha_utc(proximo)],
        )?;
        ensure!(actualizados == 1, "El trabajo {id} no está en curso");
        Ok(())
    }

    pub fn trabajos_pendientes(&self) -> Result<usize> {
        let cantidad: i64 = self.conexion()?.query_row(
            "SELECT COUNT(*) FROM trabajos WHERE estado = 'pendiente'",
            [],
            |fila| fila.get(0),
        )?;
        Ok(usize::try_from(cantidad)?)
    }

    pub fn terminar_trabajo(&self, id: i64, uso: &Uso) -> Result<()> {
        let mut conexion = self.conexion()?;
        let transaccion = conexion.transaction()?;
        let ahora = Utc::now();
        let actualizados = transaccion.execute(
            "UPDATE trabajos SET estado = 'terminado', terminado = ?2,
                 tokens_entrada = COALESCE(tokens_entrada, 0), tokens_salida = COALESCE(tokens_salida, 0),
                 proximo_intento = NULL, error = NULL, esperas_disponibilidad = 0,
                 disponibilidad_desde = NULL
             WHERE id = ?1 AND estado = 'en_curso'",
            params![id, fecha_utc(ahora)],
        )?;
        ensure!(actualizados == 1, "El trabajo {id} no está en curso");
        if uso.tokens_entrada != 0 || uso.tokens_salida != 0 || uso.costo_usd.is_some() {
            acumular_uso(&transaccion, id, ahora, uso)?;
        }
        borrar_errores_superados(&transaccion, Some(id))?;
        Ok(transaccion.commit()?)
    }

    pub(crate) fn registrar_uso(&self, id: i64, fecha: DateTime<Utc>, uso: &Uso) -> Result<()> {
        let mut conexion = self.conexion()?;
        let transaccion = conexion.transaction()?;
        acumular_uso(&transaccion, id, fecha, uso)?;
        Ok(transaccion.commit()?)
    }

    /// Reserva una ficha directa como trabajo en curso, o devuelve `None` si chocaría con uno
    /// que ya va en curso. La comprobación y la inserción van en una sola transacción: la vía
    /// directa no pasa por `tomar_trabajo`, así que sin esta reserva la cola podría tomar una
    /// ficha (o un armado `ficha`) del mismo proyecto mientras la directa escribe la suya, y
    /// dos directas podrían pisarse. Estando en curso, `tomar_trabajo` también respeta a la
    /// directa, que ya no es invisible para la cola.
    pub(crate) fn reservar_ficha_directa(
        &self,
        proyecto: &str,
        inicio: DateTime<Utc>,
    ) -> Result<Option<i64>> {
        let mut conexion = self.conexion()?;
        let transaccion = conexion.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let en_curso: Vec<(TipoTrabajo, String, String)> = {
            let mut consulta = transaccion.prepare(
                "SELECT tipo, proyecto, objetivo FROM trabajos WHERE estado = 'en_curso'",
            )?;
            let filas = consulta.query_map([], |fila| {
                Ok((leer_enum(fila, 0)?, fila.get(1)?, fila.get(2)?))
            })?;
            filas.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let suya = (TipoTrabajo::Ficha, proyecto.to_owned(), proyecto.to_owned());
        if en_curso.iter().any(|otro| chocan(&suya, otro)) {
            transaccion.commit()?;
            return Ok(None);
        }
        transaccion.execute(
            "INSERT INTO trabajos (tipo, proyecto, objetivo, estado, intentos, creado)
             VALUES (?1, ?2, ?2, 'en_curso', 0, ?3)",
            params![texto_enum(&TipoTrabajo::Ficha)?, proyecto, fecha_utc(inicio)],
        )?;
        let id = transaccion.last_insert_rowid();
        transaccion.commit()?;
        Ok(Some(id))
    }

    /// Cierra la reserva de una ficha directa con su uso y, si lo hubo, su error.
    pub(crate) fn registrar_ficha_directa(
        &self,
        id: i64,
        usos: &[(DateTime<Utc>, Uso)],
        error: Option<&str>,
    ) -> Result<()> {
        let mut conexion = self.conexion()?;
        let transaccion = conexion.transaction()?;
        let estado = if error.is_some() { "error" } else { "terminado" };
        let actualizados = transaccion.execute(
            "UPDATE trabajos SET estado = ?2, intentos = ?3, error = ?4, terminado = ?5
             WHERE id = ?1 AND estado = 'en_curso'",
            params![
                id,
                estado,
                i64::from(error.is_some()),
                error,
                fecha_utc(Utc::now()),
            ],
        )?;
        ensure!(actualizados == 1, "La ficha directa {id} no está en curso");
        for (fecha, uso) in usos {
            acumular_uso(&transaccion, id, *fecha, uso)?;
        }
        if error.is_none() {
            borrar_errores_superados(&transaccion, Some(id))?;
        }
        Ok(transaccion.commit()?)
    }

    /// Borra la reserva de una ficha directa que no llegó a llamar al proveedor: sin uso que
    /// registrar, no queda trabajo en el índice, como hasta ahora.
    pub(crate) fn borrar_reserva_ficha_directa(&self, id: i64) -> Result<()> {
        let actualizados = self.conexion()?.execute(
            "DELETE FROM trabajos WHERE id = ?1 AND estado = 'en_curso'",
            [id],
        )?;
        ensure!(actualizados == 1, "La ficha directa {id} no está en curso");
        Ok(())
    }

    pub fn fallar_trabajo(&self, id: i64, error: &str, proximo: Option<DateTime<Utc>>) -> Result<()> {
        let estado = if proximo.is_some() { "pendiente" } else { "error" };
        let actualizados = self.conexion()?.execute(
            "UPDATE trabajos SET estado = ?2, intentos = intentos + 1, error = ?3,
                 proximo_intento = ?4, esperas_disponibilidad = 0, disponibilidad_desde = NULL,
                 terminado = ?5
             WHERE id = ?1 AND estado = 'en_curso'",
            params![
                id, estado, error, proximo.map(fecha_utc),
                proximo.is_none().then(|| fecha_utc(Utc::now())),
            ],
        )?;
        ensure!(actualizados == 1, "El trabajo {id} no está en curso");
        Ok(())
    }

    /// Devuelve a `pendiente` un trabajo frenado por el tope diario sin consumir intentos ni
    /// dejarlo en error definitivo.
    pub(crate) fn diferir_trabajo_tope(
        &self,
        id: i64,
        error: &str,
        proximo: DateTime<Utc>,
    ) -> Result<()> {
        let actualizados = self.conexion()?.execute(
            "UPDATE trabajos SET estado = 'pendiente', error = ?2, proximo_intento = ?3
             WHERE id = ?1 AND estado = 'en_curso'",
            params![id, error, fecha_utc(proximo)],
        )?;
        ensure!(actualizados == 1, "El trabajo {id} no está en curso");
        Ok(())
    }

    pub(crate) fn diferir_trabajo_disponibilidad(
        &self,
        id: i64,
        error: &str,
        ahora: DateTime<Utc>,
        proximo: DateTime<Utc>,
    ) -> Result<()> {
        let actualizados = self.conexion()?.execute(
            "UPDATE trabajos SET estado = 'pendiente', error = ?2, proximo_intento = ?3,
                 esperas_disponibilidad = esperas_disponibilidad + 1,
                 disponibilidad_desde = COALESCE(disponibilidad_desde, ?4)
             WHERE id = ?1 AND estado = 'en_curso'",
            params![id, error, fecha_utc(proximo), fecha_utc(ahora)],
        )?;
        ensure!(actualizados == 1, "El trabajo {id} no está en curso");
        Ok(())
    }

    pub(crate) fn trabajos_esperando_proveedor(
        &self,
        proyecto: &str,
    ) -> Result<Vec<(String, String, String)>> {
        let conexion = self.conexion()?;
        let mut consulta = conexion.prepare(
            "SELECT objetivo, disponibilidad_desde, error FROM trabajos
             WHERE estado = 'pendiente' AND esperas_disponibilidad >= ?1 AND proyecto = ?2
             ORDER BY disponibilidad_desde, id",
        )?;
        let filas = consulta.query_map(params![ESPERAS_PROVEEDOR_VISIBLES, proyecto], |fila| {
            Ok((fila.get(0)?, fila.get(1)?, fila.get(2)?))
        })?;
        Ok(filas.collect::<rusqlite::Result<_>>()?)
    }

    pub fn cantidad_trabajos_esperando_proveedor(&self) -> Result<usize> {
        let cantidad: i64 = self.conexion()?.query_row(
            "SELECT count(*) FROM trabajos WHERE estado = 'pendiente' AND esperas_disponibilidad >= ?1",
            [ESPERAS_PROVEEDOR_VISIBLES],
            |fila| fila.get(0),
        )?;
        Ok(usize::try_from(cantidad)?)
    }

    pub fn trabajos_con_error(&self, proyecto: Option<&str>) -> Result<Vec<(Trabajo, String)>> {
        let conexion = self.conexion()?;
        let mut consulta = conexion.prepare(
            "SELECT id, tipo, proyecto, objetivo, intentos, esperas_frescura, error FROM trabajos
             WHERE estado = 'error' AND (?1 IS NULL OR proyecto = ?1)
             ORDER BY creado, id",
        )?;
        let filas = consulta.query_map([proyecto], |fila| Ok((leer_trabajo(fila)?, fila.get(6)?)))?;
        Ok(filas.collect::<rusqlite::Result<_>>()?)
    }

    pub fn uso_del_dia(&self, dia: NaiveDate) -> Result<Uso> {
        let siguiente = dia.succ_opt().ok_or_else(|| anyhow!("No se puede calcular el día siguiente a {dia}"))?;
        let inicio = inicio_del_dia_en_zona(dia, &Local)?;
        let fin = inicio_del_dia_en_zona(siguiente, &Local)?;
        let (tokens_entrada, tokens_salida, costo_usd): (i64, i64, Option<f64>) =
            self.conexion()?.query_row(
                "SELECT COALESCE(SUM(tokens_entrada), 0), COALESCE(SUM(tokens_salida), 0), SUM(costo_usd)
                 FROM uso_intentos WHERE fecha >= ?1 AND fecha < ?2",
                params![fecha_utc(inicio), fecha_utc(fin)],
                |fila| Ok((fila.get(0)?, fila.get(1)?, fila.get(2)?)),
            )?;
        Ok(Uso {
            tokens_entrada: u64::try_from(tokens_entrada)?,
            tokens_salida: u64::try_from(tokens_salida)?,
            costo_usd,
        })
    }

    /// El uso registrado desde `desde` por los trabajos de reconstrucción del proyecto, con el
    /// de cada intento (también los que fallaron).
    pub fn uso_reconstruccion(&self, proyecto: &str, desde: DateTime<Utc>) -> Result<Uso> {
        let (tokens_entrada, tokens_salida, costo_usd): (i64, i64, Option<f64>) =
            self.conexion()?.query_row(
                "SELECT COALESCE(SUM(uso.tokens_entrada), 0), COALESCE(SUM(uso.tokens_salida), 0),
                        SUM(uso.costo_usd)
                 FROM uso_intentos AS uso JOIN trabajos ON trabajos.id = uso.trabajo_id
                 WHERE trabajos.proyecto = ?1 AND trabajos.tipo LIKE 'reconstruir_%'
                   AND uso.fecha >= ?2",
                params![proyecto, fecha_utc(desde)],
                |fila| Ok((fila.get(0)?, fila.get(1)?, fila.get(2)?)),
            )?;
        Ok(Uso {
            tokens_entrada: u64::try_from(tokens_entrada)?,
            tokens_salida: u64::try_from(tokens_salida)?,
            costo_usd,
        })
    }

    /// El error que dejó el último fallo del trabajo, si tiene uno. Un trabajo que se reintenta
    /// lo conserva hasta que termina.
    pub(crate) fn error_de_trabajo(&self, id: i64) -> Result<Option<String>> {
        Ok(self
            .conexion()?
            .query_row("SELECT error FROM trabajos WHERE id = ?1", [id], |fila| fila.get(0))
            .optional()?
            .flatten())
    }

    /// Los objetivos de los trabajos de un tipo y proyecto que quedaron en error definitivo (sin
    /// más reintentos) con un error que contiene `texto`.
    pub fn objetivos_con_error_definitivo(
        &self,
        tipo: TipoTrabajo,
        proyecto: &str,
        texto: &str,
    ) -> Result<HashSet<String>> {
        let conexion = self.conexion()?;
        // `instr` y no `LIKE`: el texto se busca tal cual, sin comodines.
        let mut consulta = conexion.prepare(
            "SELECT DISTINCT objetivo FROM trabajos
             WHERE tipo = ?1 AND proyecto = ?2 AND estado = 'error'
               AND instr(COALESCE(error, ''), ?3) > 0",
        )?;
        let filas = consulta.query_map(params![texto_enum(&tipo)?, proyecto, texto], |fila| fila.get(0))?;
        Ok(filas.collect::<rusqlite::Result<_>>()?)
    }

    /// Cuántos trabajos de reconstrucción del proyecto están en error definitivo por una causa
    /// que ni es una respuesta que no pasó la validación (su error contiene `validacion`) ni un
    /// presupuesto agotado (su error es exactamente `presupuesto`). Esos trabajos detienen el plan.
    pub fn trabajos_de_reconstruccion_detenidos(
        &self,
        proyecto: &str,
        validacion: &str,
        presupuesto: &str,
    ) -> Result<usize> {
        let cantidad: i64 = self.conexion()?.query_row(
            "SELECT count(*) FROM trabajos
             WHERE proyecto = ?1 AND tipo LIKE 'reconstruir_%' AND estado = 'error'
               AND instr(COALESCE(error, ''), ?2) = 0 AND COALESCE(error, '') != ?3",
            params![proyecto, validacion, presupuesto],
            |fila| fila.get(0),
        )?;
        Ok(usize::try_from(cantidad)?)
    }

    /// Los objetivos distintos de los trabajos de un tipo y proyecto, en cualquier estado.
    pub(crate) fn objetivos_de_trabajos(&self, tipo: TipoTrabajo, proyecto: &str) -> Result<Vec<String>> {
        let conexion = self.conexion()?;
        let mut consulta = conexion.prepare(
            "SELECT DISTINCT objetivo FROM trabajos WHERE tipo = ?1 AND proyecto = ?2 ORDER BY objetivo",
        )?;
        let filas = consulta.query_map(params![texto_enum(&tipo)?, proyecto], |fila| fila.get(0))?;
        Ok(filas.collect::<rusqlite::Result<_>>()?)
    }

    pub fn lectura(&self, lector: &str, archivo: &str) -> Result<Option<(i64, i64)>> {
        Ok(self
            .conexion()?
            .query_row(
                "SELECT mtime, tamano FROM lecturas WHERE lector = ?1 AND archivo = ?2",
                params![lector, archivo],
                |fila| Ok((fila.get(0)?, fila.get(1)?)),
            )
            .optional()?)
    }

    pub fn guardar_lectura(&self, lector: &str, archivo: &str, mtime: i64, tamano: i64) -> Result<()> {
        self.conexion()?.execute(
            "INSERT INTO lecturas (lector, archivo, mtime, tamano) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(lector, archivo) DO UPDATE SET mtime = excluded.mtime, tamano = excluded.tamano",
            params![lector, archivo, mtime, tamano],
        )?;
        Ok(())
    }
}

fn migrar_uso_de_trabajos_borrados(transaccion: &Transaction<'_>) -> Result<()> {
    let clave_antigua: bool = transaccion.query_row(
        "SELECT EXISTS (
             SELECT 1 FROM pragma_foreign_key_list('uso_intentos')
             WHERE \"table\" = 'trabajos' AND on_delete != 'SET NULL'
         )",
        [],
        |fila| fila.get(0),
    )?;
    if clave_antigua {
        // El consumo sigue formando parte del límite diario después de borrar el trabajo.
        transaccion.execute_batch(
            "ALTER TABLE uso_intentos RENAME TO uso_intentos_anterior;
             CREATE TABLE uso_intentos (
                 trabajo_id INTEGER REFERENCES trabajos(id) ON DELETE SET NULL,
                 fecha TEXT NOT NULL,
                 tokens_entrada INTEGER NOT NULL,
                 tokens_salida INTEGER NOT NULL,
                 costo_usd REAL
             );
             INSERT INTO uso_intentos
             SELECT trabajos.id, uso.fecha, uso.tokens_entrada, uso.tokens_salida, uso.costo_usd
             FROM uso_intentos_anterior AS uso LEFT JOIN trabajos ON trabajos.id = uso.trabajo_id;
             DROP TABLE uso_intentos_anterior;
             CREATE INDEX uso_intentos_fecha ON uso_intentos(fecha);",
        )?;
    }
    Ok(())
}

fn borrar_errores_superados(transaccion: &Transaction<'_>, id_exito: Option<i64>) -> Result<()> {
    let fallo = fecha_ordenable_sql("error.terminado");
    let exito = fecha_ordenable_sql("exito.terminado");
    let creado_error = fecha_ordenable_sql("error.creado");
    let creado_exito = fecha_ordenable_sql("exito.creado");
    // Para errores antiguos de cola sin fecha de cierre, se usa el orden de creación
    // registrado. Si el éxito ya podía estar en curso, no se infiere qué resultado llegó primero.
    transaccion.execute(
        &format!(
            "DELETE FROM trabajos AS error WHERE error.estado = 'error' AND EXISTS (
                 SELECT 1 FROM trabajos AS exito
                 WHERE exito.estado = 'terminado' AND exito.tipo = error.tipo
                   AND exito.proyecto = error.proyecto AND exito.objetivo = error.objetivo
                   AND ((?1 IS NULL AND error.tipo = 'ficha') OR exito.id = ?1)
                   AND CASE
                       WHEN error.terminado IS NOT NULL THEN {fallo} < {exito}
                            OR (?1 IS NOT NULL AND {fallo} = {exito})
                       WHEN ?1 IS NOT NULL THEN 1
                       ELSE error.id < exito.id AND {creado_error} < {creado_exito}
                   END
             )"
        ),
        [id_exito],
    )?;
    Ok(())
}

fn acumular_uso(transaccion: &Transaction<'_>, id: i64, fecha: DateTime<Utc>, uso: &Uso) -> Result<()> {
    let entrada = i64::try_from(uso.tokens_entrada)?;
    let salida = i64::try_from(uso.tokens_salida)?;
    let actualizados = transaccion.execute(
        "UPDATE trabajos SET tokens_entrada = COALESCE(tokens_entrada, 0) + ?2,
             tokens_salida = COALESCE(tokens_salida, 0) + ?3,
             costo_usd = CASE WHEN ?4 IS NULL THEN costo_usd ELSE COALESCE(costo_usd, 0) + ?4 END
         WHERE id = ?1",
        params![id, entrada, salida, uso.costo_usd],
    )?;
    ensure!(actualizados == 1, "No existe el trabajo {id} para registrar su uso");
    transaccion.execute(
        "INSERT INTO uso_intentos (trabajo_id, fecha, tokens_entrada, tokens_salida, costo_usd)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![id, fecha_utc(fecha), entrada, salida, uso.costo_usd],
    )?;
    Ok(())
}

fn fecha_utc(fecha: DateTime<Utc>) -> String {
    fecha.to_rfc3339_opts(SecondsFormat::Nanos, true)
}

fn fecha_ordenable_sql(campo: &str) -> String {
    // Para comparar fechas UTC, se omite el sufijo y se igualan las fracciones equivalentes.
    format!(
        "upper(substr({campo}, 1, 19)) ||
         rtrim(replace(substr(upper({campo}), 20), '+00:00', ''), 'Z0.')"
    )
}

fn texto_enum(valor: &impl Serialize) -> Result<String> {
    let serde_json::Value::String(texto) = serde_json::to_value(valor)? else {
        return Err(anyhow!("El valor del índice debe ser un nombre"));
    };
    Ok(texto)
}

fn leer_enum<T: DeserializeOwned>(fila: &Row<'_>, columna: usize) -> rusqlite::Result<T> {
    let texto: String = fila.get(columna)?;
    T::deserialize(texto.into_deserializer()).map_err(|error: serde::de::value::Error| {
        rusqlite::Error::FromSqlConversionFailure(
            columna,
            rusqlite::types::Type::Text,
            Box::new(error),
        )
    })
}

fn leer_documento(fila: &Row<'_>) -> rusqlite::Result<DocIndexado> {
    Ok(DocIndexado {
        id: fila.get(0)?,
        proyecto: fila.get(1)?,
        tipo: leer_enum(fila, 2)?,
        titulo: fila.get(3)?,
        cuerpo: fila.get(4)?,
        ruta: fila.get(5)?,
        fecha: fila.get(6)?,
        agente: fila.get(7)?,
    })
}

fn leer_trabajo(fila: &Row<'_>) -> rusqlite::Result<Trabajo> {
    Ok(Trabajo {
        id: fila.get(0)?,
        tipo: leer_enum(fila, 1)?,
        proyecto: fila.get(2)?,
        objetivo: fila.get(3)?,
        intentos: fila.get(4)?,
        esperas_frescura: fila.get(5)?,
    })
}

/// Si dos trabajos no pueden correr a la vez porque escribirían lo mismo o uno leería lo que
/// el otro todavía está escribiendo. Trabajos de proyectos distintos nunca chocan: escriben en
/// carpetas y documentos distintos. Dentro de un proyecto chocan:
///
/// - el mismo trabajo (mismo tipo y objetivo): el mismo archivo y el mismo documento;
/// - un acta con una actualización de componente: el acta encola la actualización al terminar
///   de escribir su cambio, y la actualización trabaja con la lista de cambios que haya al
///   empezar; solapadas, la actualización miraría la lista sin el cambio del acta en curso;
/// - la ficha y el objetivo `ficha` del armado: el mismo `FICHA.md`;
/// - una actualización de componente y el armado de su página: el mismo archivo;
/// - la lectura y cualquier objetivo de armado: el armado lee todos los hechos y la lectura
///   todavía puede escribir los de un lote en curso;
/// - dos objetivos de armado del mismo grupo (`linea:` del mismo mes, `ideas:` o
///   `decisiones:` del mismo grupo): podrían escribir el mismo documento, y al reintentar uno
///   podría borrar lo escrito por el otro.
///
/// El resto sí puede correr en paralelo: lotes distintos escriben hechos distintos, y páginas,
/// meses, grupos y tipos de documento distintos no se pisan.
fn chocan(
    a: &(TipoTrabajo, String, String),
    b: &(TipoTrabajo, String, String),
) -> bool {
    let (tipo_a, proyecto_a, objetivo_a) = a;
    let (tipo_b, proyecto_b, objetivo_b) = b;
    if proyecto_a != proyecto_b {
        return false;
    }
    if tipo_a == tipo_b && objetivo_a == objetivo_b {
        return true;
    }
    use TipoTrabajo::*;
    match (*tipo_a, *tipo_b) {
        (ProcesarActa, ActualizarComponente) | (ActualizarComponente, ProcesarActa) => true,
        (Ficha, ReconstruirArmado) => objetivo_b == "ficha",
        (ReconstruirArmado, Ficha) => objetivo_a == "ficha",
        (ActualizarComponente, ReconstruirArmado) => {
            *objetivo_b == format!("componente:{objetivo_a}")
                || objetivo_b == "ficha"
                || objetivo_b.starts_with("linea:")
        }
        (ReconstruirArmado, ActualizarComponente) => {
            *objetivo_a == format!("componente:{objetivo_b}")
                || objetivo_a == "ficha"
                || objetivo_a.starts_with("linea:")
        }
        (ReconstruirLectura, ReconstruirArmado) | (ReconstruirArmado, ReconstruirLectura) => {
            true
        }
        (ReconstruirArmado, ReconstruirArmado) => chocan_armado(objetivo_a, objetivo_b),
        _ => false,
    }
}

/// Si dos objetivos de armado del mismo proyecto pueden pisarse los documentos que escriben:
/// las líneas del mismo mes (incluidas sus partes), los grupos de ideas o de decisiones con
/// el mismo nombre (también en partes) y la ficha con cualquier página de componente que lee.
fn chocan_armado(a: &str, b: &str) -> bool {
    if (a == "ficha" && b.starts_with("componente:"))
        || (b == "ficha" && a.starts_with("componente:"))
    {
        return true;
    }
    if let (Some(mes_a), Some(mes_b)) = (mes_de_linea(a), mes_de_linea(b)) {
        return mes_a == mes_b;
    }
    ["ideas:", "decisiones:"].iter().any(|prefijo| {
        matches!((grupo_de(a, prefijo), grupo_de(b, prefijo)), (Some(ga), Some(gb)) if ga == gb)
    })
}

/// Resuelve el primer instante válido de `dia` en `zona` (en UTC). Si el cambio de horario de
/// verano salta la medianoche `00:00`, avanza minuto a minuto hasta encontrar el primer minuto
/// existente del día.
pub(crate) fn inicio_del_dia_en_zona<Tz: chrono::TimeZone>(
    dia: NaiveDate,
    zona: &Tz,
) -> Result<DateTime<Utc>> {
    for minuto in 0..=240 {
        if let Some(hora) = NaiveTime::from_num_seconds_from_midnight_opt(minuto * 60, 0)
            && let Some(instante) = zona.from_local_datetime(&dia.and_time(hora)).earliest()
        {
            return Ok(instante.with_timezone(&Utc));
        }
    }
    anyhow::bail!("No se pudo resolver el inicio local del día {dia}")
}

/// El mes `AAAA-MM` de un objetivo `linea:<mes>` o `linea:<mes>:<parte>`.
fn mes_de_linea(objetivo: &str) -> Option<&str> {
    objetivo
        .strip_prefix("linea:")
        .and_then(|resto| resto.split(':').next())
        .filter(|mes| !mes.is_empty())
}

/// El grupo de un objetivo `<prefijo><grupo>` o `<prefijo><grupo>:<parte>`, con `prefijo`
/// terminando en `:`. Es el mismo corte que hace la reconstrucción al despachar el objetivo.
fn grupo_de<'a>(objetivo: &'a str, prefijo: &str) -> Option<&'a str> {
    let resto = objetivo.strip_prefix(prefijo)?;
    if resto.is_empty() {
        return None;
    }
    Some(match resto.rsplit_once(':') {
        Some((grupo, parte))
            if !grupo.is_empty()
                && !parte.is_empty()
                && parte.bytes().all(|byte| byte.is_ascii_digit()) =>
        {
            grupo
        }
        _ => resto,
    })
}

#[cfg(test)]
mod pruebas_mutex {
    use super::*;

    #[test]
    fn indice_se_recupera_de_un_mutex_envenenado() {
        let dir = tempfile::tempdir().unwrap();
        let indice = Indice::abrir(&dir.path().join("indice.db")).unwrap();
        std::thread::scope(|hilos| {
            let h = hilos.spawn(|| {
                let _guardia = indice.conexion.lock().unwrap();
                panic!("envenenar mutex de prueba");
            });
            let _ = h.join();
        });

        assert_eq!(indice.trabajos_pendientes().unwrap(), 0);
    }

    #[test]
    fn inicio_del_dia_resuelve_salto_dst_en_medianoche() {
        use chrono::{FixedOffset, MappedLocalTime, NaiveDateTime, Offset, TimeZone};

        /// Zona ficticia que salta de 00:00 a 01:00 el 2026-09-06 (como zonas con DST a medianoche).
        #[derive(Clone, Copy)]
        struct ZonaSaltoMedianoche;

        impl TimeZone for ZonaSaltoMedianoche {
            type Offset = FixedOffset;

            fn from_offset(_offset: &Self::Offset) -> Self {
                ZonaSaltoMedianoche
            }

            fn offset_from_local_date(&self, _local: &NaiveDate) -> MappedLocalTime<Self::Offset> {
                MappedLocalTime::Single(FixedOffset::west_opt(4 * 3600).unwrap())
            }

            fn offset_from_local_datetime(
                &self,
                local: &NaiveDateTime,
            ) -> MappedLocalTime<Self::Offset> {
                let salto = NaiveDate::from_ymd_opt(2026, 9, 6).unwrap();
                if local.date() == salto && local.time() < NaiveTime::from_hms_opt(1, 0, 0).unwrap() {
                    MappedLocalTime::None
                } else if local.date() >= salto {
                    MappedLocalTime::Single(FixedOffset::west_opt(3 * 3600).unwrap())
                } else {
                    MappedLocalTime::Single(FixedOffset::west_opt(4 * 3600).unwrap())
                }
            }

            fn offset_from_utc_date(&self, _utc: &NaiveDate) -> Self::Offset {
                FixedOffset::west_opt(4 * 3600).unwrap().fix()
            }

            fn offset_from_utc_datetime(&self, _utc: &NaiveDateTime) -> Self::Offset {
                FixedOffset::west_opt(4 * 3600).unwrap().fix()
            }
        }

        let dia = NaiveDate::from_ymd_opt(2026, 9, 6).unwrap();
        let inicio = inicio_del_dia_en_zona(dia, &ZonaSaltoMedianoche).unwrap();
        // 01:00 en UTC-3 equivale a 04:00Z.
        assert_eq!(inicio, Utc.with_ymd_and_hms(2026, 9, 6, 4, 0, 0).unwrap());
    }
}
