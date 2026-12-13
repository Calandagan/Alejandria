//! El escriba: convierte cada acta en una entrada de cambio con una IA barata, bajo la regla del
//! notario (nada entra sin una fuente que se pueda comprobar).
//!
//! Todo lo que se puede calcular sin el modelo (archivos, pruebas, ubicación, autoría) lo arma
//! `campos`; el modelo solo redacta título, cuerpo y componentes, y `notario` valida su respuesta.

pub mod campos;
pub mod http;
pub mod instrucciones;
pub mod notario;
mod proceso;
pub mod proveedor;
pub mod selector;

use std::collections::HashSet;
use std::fmt::{self, Write as _};
use std::panic::{self, AssertUnwindSafe};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration as DuracionStd;

use anyhow::{Context, Result, anyhow, bail, ensure};
use chrono::{DateTime, Duration, Local, Utc};
use globset::GlobSet;
use serde_json::{Value, json};

use crate::biblioteca::Biblioteca;
use crate::config::Idioma;
use crate::conversaciones;
use crate::documento::huella;
use crate::git;
use crate::indice::{Indice, TipoTrabajo, Trabajo, Uso, inicio_del_dia_en_zona};
use crate::modelo::{Acta, ArchivoTocado, Cambio, Origen, id_cambio_de_acta};
use crate::proyectos::{
    ProyectoConfig, UbicacionConfig, cargar_proyectos, esta_dentro_de, normalizar, relativa,
};
use crate::reconstruccion;
use crate::servicio::herramientas::{doc_de_cambio, doc_de_ficha};
use crate::secretos::{Exclusiones, Filtro, recortar};
use crate::vigilante::compilar_globs;
use campos::{
    MaterialConversacion, archivo_sucio, armar_archivos, armar_verificacion, ediciones_material,
    referencias_validas, ruta_absoluta, ultimos_mensajes,
};
pub use campos::clasificar_prueba;
use notario::{citas_en, validar_ficha, validar_redaccion_cambio};
pub use notario::validar_redaccion;
use proveedor::{ErrorClaude, ErrorDisponibilidad, Proveedor, Respuesta};

const LIMITE_MENSAJES: usize = 12_000;
const LIMITE_DIFF: usize = 6_000;
const LIMITE_DOCUMENTO_FICHA: usize = 8_000;
const LIMITE_ERROR: usize = 2_000;
const MARCA_RECORTE: &str = " [recortado]";
const MAX_ESPERAS_FRESCURA: u32 = 5;
/// Esperas, en minutos, antes de cada reintento: los fallos 1 a 5 programan uno; el sexto deja el
/// trabajo en error.
const ESPERAS_REINTENTO_MINUTOS: [i64; 5] = [1, 5, 15, 60, 60];
const ESPERA_DISPONIBILIDAD_MINUTOS: i64 = 60;
const TOPE_DIARIO_ALCANZADO: &str = "Se alcanzó el tope diario de tokens del escriba.";
/// Error de un trabajo de reconstrucción que ya no cabe en el presupuesto aprobado. No se
/// reintenta: el trabajo espera en error a que `reconstruccion::aprobar` lo reabra.
pub const PRESUPUESTO_AGOTADO: &str = "Se alcanzó el presupuesto aprobado de la reconstrucción.";

pub struct Escriba {
    pub biblioteca: Biblioteca,
    pub indice: Indice,
    pub proyectos: Vec<ProyectoConfig>,
    pub proveedor: Arc<dyn Proveedor>,
    pub tope_tokens_diario: u64,
    /// Cuántos trabajos puede procesar a la vez el trabajador (`correr`).
    pub trabajos_simultaneos: usize,
    /// Serializa el avance de las reconstrucciones: dos trabajadores que terminan a la vez no
    /// deben encolar la fase siguiente dos veces ni cerrarla con un trabajo suyo en curso.
    pub avance: Mutex<()>,
    pub exclusiones: Exclusiones,
    /// Carpeta de datos: la reconstrucción guarda ahí su plan, sus hechos y sus manifiestos.
    pub datos: PathBuf,
    /// Idioma en que el escriba redacta las instrucciones para los cambios, fichas y reconstrucción.
    pub idioma: Idioma,
}

/// Lo que `rehacer_reconstruccion` borró de la corrida anterior.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Rehecho {
    pub cambios: usize,
    pub ideas: usize,
    pub decisiones: usize,
    pub componentes: usize,
    pub ficha: bool,
}

impl Escriba {
    pub(crate) fn idioma_actual(&self) -> Idioma {
        self.proveedor.idioma_override().unwrap_or(self.idioma)
    }

    /// Recupera actas sin cambio y sin trabajo pendiente, en curso o en error.
    pub fn barrer_actas_huerfanas(&self) -> Result<usize> {
        let proyectos = self.proyectos_actuales()?;
        let mut encoladas = 0;
        for proyecto in proyectos {
            let actas = self.biblioteca.listar_actas(&proyecto.slug)?;
            let cambios = self.biblioteca.listar_cambios(&proyecto.slug)?;
            let cambios_por_id: HashSet<_> = cambios
                .iter()
                .map(|(cambio, _)| cambio.id.as_str())
                .collect();
            let actas_procesadas: HashSet<_> = cambios
                .iter()
                .filter_map(|(cambio, _)| cambio.acta_id.as_deref())
                .collect();
            for acta in actas {
                let cambio_id = id_cambio_de_acta(&acta.id);
                if cambios_por_id.contains(cambio_id.as_str())
                    || actas_procesadas.contains(acta.id.as_str())
                {
                    continue;
                }
                if self
                    .indice
                    .asegurar_trabajo_acta(&acta.proyecto, &acta.id)?
                {
                    encoladas += 1;
                }
            }
        }
        if encoladas > 0 {
            tracing::info!(encoladas, "Se recuperaron actas sin trabajo vivo");
        }
        Ok(encoladas)
    }

    pub fn procesar_acta(&self, proyecto: &str, acta_id: &str) -> Result<Uso> {
        self.procesar_acta_con(proyecto, acta_id, |prompt| self.completar_filtrado(prompt))
    }

    fn procesar_acta_con(
        &self,
        proyecto: &str,
        acta_id: &str,
        completar: impl FnMut(&str) -> Result<Respuesta>,
    ) -> Result<Uso> {
        let acta = self.biblioteca.leer_acta(proyecto, acta_id)?;
        // Si un intento anterior alcanzó a guardar el cambio y falló después (al indexarlo, por
        // ejemplo), el trabajo se reintenta: llamar de nuevo al modelo sería pagar dos veces por
        // lo que ya está escrito. Basta con terminar de indexarlo.
        let cambio_id = id_cambio_de_acta(&acta.id);
        if let Ok((cambio, cuerpo)) = self.biblioteca.leer_cambio(&acta.proyecto, &cambio_id) {
            self.indexar_cambio(&cambio, &cuerpo)?;
            // Puede que el intento anterior haya caído antes de encolar las páginas.
            self.encolar_actualizaciones_de_componentes(&cambio);
            return Ok(uso_vacio());
        }

        let proyectos = self.proyectos_actuales()?;
        let configuracion = Self::proyecto(&proyectos, proyecto)?;
        let (mut conversacion, conversacion_no_identificada) = self.ubicar_conversacion(&acta)?;
        if let Some(copia) = conversacion.as_mut() {
            self.acotar_conversacion_al_acta(&acta, copia)?;
        }
        let archivos = armar_archivos(&acta, conversacion.as_ref());
        let (verificacion, pruebas_material) = armar_verificacion(&acta, conversacion.as_ref());
        let referencias = referencias_validas(&acta, conversacion.as_ref());
        let diff = self.diff_del_cambio(&acta, &archivos, &proyectos);
        let (ediciones, ediciones_omitidas) = ediciones_material(&acta, conversacion.as_ref());
        let pruebas_omitidas = verificacion.pruebas.len().saturating_sub(pruebas_material.len());
        let mut acta_para_modelo = acta.clone();
        // La lista cruda de archivos declarados se repite entera en `archivos`: no se le manda dos
        // veces al modelo. `archivos_git` sí queda: es corta y vaciarla hacía que el modelo la
        // leyera como «el acta no tiene archivos de git».
        acta_para_modelo.archivos_declarados.clear();
        let archivos_para_modelo: Vec<_> = archivos
            .iter()
            .filter(|archivo| archivo.fuente != crate::modelo::FuenteArchivo::Declarado)
            .cloned()
            .collect();
        let mensajes = conversacion
            .as_ref()
            .map(|copia| ultimos_mensajes(&copia.cuerpo, LIMITE_MENSAJES))
            .unwrap_or_default();
        let material = json!({
            "acta": acta_para_modelo,
            "conversacion_no_identificada": conversacion_no_identificada,
            "conversacion_pudo_quedar_incompleta": conversacion.as_ref().is_some_and(|copia| copia.encabezado.fin < acta.fecha),
            "mensajes_recientes": mensajes,
            "archivos": archivos_para_modelo,
            "ediciones": ediciones,
            "ediciones_omitidas": ediciones_omitidas,
            "pruebas": pruebas_material,
            "pruebas_omitidas": pruebas_omitidas,
            "diff": diff,
            "componentes_disponibles": configuracion.componentes,
            "referencias_validas": referencias.para_el_modelo,
        });
        let idioma = self.idioma_actual();
        let instrucciones = format!(
            "{}\n\nMaterial de la acta:\n{}",
            instrucciones::acta(idioma),
            serde_json::to_string_pretty(&material)?
        );
        let (redaccion, uso) = completar_validado(
            &instrucciones,
            instrucciones::cierre_correccion_cambio(idioma),
            completar,
            |texto| validar_redaccion_cambio(texto, &referencias.validas, &configuracion.componentes),
        )?;
        let mut agente = acta.agente.clone();
        if let Some(copia) = &conversacion {
            agente.herramienta = copia.encabezado.herramienta.clone();
        }
        let cambio = Cambio {
            id: cambio_id,
            acta_id: Some(acta.id.clone()),
            proyecto: acta.proyecto.clone(),
            fecha: acta.fecha,
            agente,
            titulo: redaccion.titulo,
            componentes: redaccion.componentes,
            ubicacion: acta.ubicacion.clone(),
            archivos,
            commits: acta.ubicacion.commit.iter().cloned().collect(),
            verificacion,
            pendiente: acta.pendiente.clone(),
            origen: Origen::Acta,
            fuentes: citas_en(&redaccion.cuerpo, &referencias.validas).into_iter().collect(),
            conversacion_no_identificada,
            conversacion_pudo_quedar_incompleta: conversacion
                .as_ref()
                .is_some_and(|copia| copia.encabezado.fin < acta.fecha),
        };

        self.biblioteca
            .guardar_cambio(&cambio, &redaccion.cuerpo, &self.proveedor.nombre())?;
        self.indexar_cambio(&cambio, &redaccion.cuerpo)?;
        self.encolar_actualizaciones_de_componentes(&cambio);
        Ok(uso)
    }

    /// Encola la actualización de la página de cada componente del cambio que ya tiene una. Un
    /// error aquí no hace fallar el acta: su cambio ya está guardado e indexado, y la página se
    /// pondrá al día con el próximo cambio del componente.
    fn encolar_actualizaciones_de_componentes(&self, cambio: &Cambio) {
        for componente in &cambio.componentes {
            let encolado = self
                .biblioteca
                .leer_componente(&cambio.proyecto, componente)
                .and_then(|pagina| match pagina {
                    Some(_) => self
                        .indice
                        .encolar_actualizacion_componente(&cambio.proyecto, componente)
                        .map(|_| ()),
                    None => Ok(()),
                });
            if let Err(error) = encolado {
                tracing::warn!(
                    proyecto = %cambio.proyecto,
                    %componente,
                    "No se pudo encolar la actualización de la página del componente: {error:#}"
                );
            }
        }
    }

    pub fn generar_ficha(&self, proyecto: &str) -> Result<Uso> {
        let inicio = Utc::now();
        ensure!(!self.tope_alcanzado(inicio, &[])?, TOPE_DIARIO_ALCANZADO);
        // La vía directa no pasa por la cola: reserva su sitio como trabajo en curso para
        // respetar la misma regla de choques (una ficha o un armado `ficha` del mismo proyecto
        // en curso la bloquean, y ella bloquea a la cola mientras genera).
        let Some(id_reserva) = self.indice.reservar_ficha_directa(proyecto, inicio)? else {
            bail!("Ya hay una ficha en curso para {proyecto}; inténtalo cuando termine");
        };
        let mut usos = Vec::new();
        let resultado = panic::catch_unwind(AssertUnwindSafe(|| {
            self.generar_ficha_con(proyecto, |prompt| {
                let fecha = Utc::now();
                ensure!(!self.tope_alcanzado(fecha, &usos)?, TOPE_DIARIO_ALCANZADO);
                let respuesta = match self.completar_filtrado(prompt) {
                    Ok(respuesta) => respuesta,
                    Err(error) => {
                        if let Some(uso) = ErrorClaude::uso_en(&error) {
                            usos.push((fecha, uso.clone()));
                        }
                        return Err(error);
                    }
                };
                usos.push((fecha, respuesta.uso.clone()));
                Ok(respuesta)
            })
        }));
        match resultado {
            Ok(resultado) => {
                if !usos.is_empty() {
                    let error = resultado.as_ref().err().map(error_registrable);
                    self.indice.registrar_ficha_directa(id_reserva, &usos, error.as_deref())?;
                } else {
                    self.indice.borrar_reserva_ficha_directa(id_reserva)?;
                }
                resultado
            }
            Err(carga) => {
                if !usos.is_empty() {
                    let _ = self.indice.registrar_ficha_directa(
                        id_reserva,
                        &usos,
                        Some(&format!("pánico al generar la ficha: {}", mensaje_de_panico(carga.as_ref()))),
                    );
                } else {
                    let _ = self.indice.borrar_reserva_ficha_directa(id_reserva);
                }
                panic::resume_unwind(carga);
            }
        }
    }

    fn generar_ficha_con(
        &self,
        proyecto: &str,
        completar: impl FnMut(&str) -> Result<Respuesta>,
    ) -> Result<Uso> {
        let proyectos = self.proyectos_actuales()?;
        let configuracion = Self::proyecto(&proyectos, proyecto)?;
        let (documentos, referencias) = self.documentos_ficha(configuracion)?;
        ensure!(!documentos.is_empty(), "el proyecto no tiene documentos de ficha indexados");
        let material = json!({"documentos": documentos});
        let idioma = self.idioma_actual();
        let instrucciones = format!(
            "{}\n\nDocumentación disponible:\n{}",
            instrucciones::ficha(idioma),
            serde_json::to_string_pretty(&material)?
        );
        let (texto, uso) = completar_validado(
            &instrucciones,
            instrucciones::cierre_correccion_ficha(idioma),
            completar,
            |texto| validar_ficha(texto, &referencias),
        )?;
        self.biblioteca
            .guardar_ficha(proyecto, &texto, &self.proveedor.nombre())?;
        self.indice.indexar(&doc_de_ficha(proyecto, &texto))?;
        Ok(uso)
    }

    /// Toma un trabajo, lo procesa y lo marca como terminado o fallido. Devuelve `true` si tomó
    /// uno. Solo devuelve `Err` si ni siquiera pudo anotar el resultado en el índice.
    pub fn procesar_siguiente(&self, ahora: DateTime<Utc>) -> Result<bool> {
        if self.tope_alcanzado(ahora, &[])? {
            return Ok(false);
        }
        let Some(trabajo) = self.indice.tomar_trabajo(ahora)? else {
            return Ok(false);
        };
        // Un pánico en el procesamiento (un proveedor roto, un caso que nadie previó) no debe
        // dejar el trabajo `en_curso` hasta el próximo reinicio ni matar al trabajador: se
        // convierte en un fallo más, con reintento.
        let resultado = panic::catch_unwind(AssertUnwindSafe(|| {
            if trabajo.tipo == TipoTrabajo::ProcesarActa {
                let acta = self.biblioteca.leer_acta(&trabajo.proyecto, &trabajo.objetivo)?;
                let (conversacion, _) = self.ubicar_conversacion(&acta)?;
                let esta_vieja = conversacion
                    .as_ref()
                    .is_some_and(|copia| copia.encabezado.fin < acta.fecha);
                let espera_copia = conversacion.is_none() && acta.sesion.is_some();
                if (esta_vieja || espera_copia) && trabajo.esperas_frescura < MAX_ESPERAS_FRESCURA {
                    self.indice.diferir_trabajo_frescura(
                        trabajo.id,
                        ahora + Duration::minutes(2),
                    )?;
                    return Ok((true, uso_vacio()));
                }
            }
            self.ejecutar_trabajo(&trabajo, ahora).map(|uso| (false, uso))
        }))
            .unwrap_or_else(|carga| {
                Err(anyhow!(
                    "el procesamiento entró en pánico: {}",
                    mensaje_de_panico(carga.as_ref())
                ))
            });
        match resultado {
            Ok((true, _)) => return Ok(true),
            Ok((false, _)) => {
                escribir_trabajo(trabajo.id, "marcar el trabajo como terminado", || {
                    self.indice.terminar_trabajo(trabajo.id, &uso_vacio())
                })?;
                // Un trabajo de la reconstrucción puede cerrar su fase: se encola lo que sigue.
                // Si eso falla, el trabajo ya quedó terminado; lo reintentan el arranque del
                // servidor y el barrido periódico (`avanzar_reconstrucciones`).
                self.avanzar_tras(&trabajo);
            }
            Err(error) => {
                // Alcanzar el tope diario a mitad de un trabajo (por ejemplo, en el intento de
                // corrección) no debe consumir intentos ni dejar el trabajo en error definitivo: se
                // difiere hasta el inicio del día local siguiente.
                if error.chain().any(|causa| causa.to_string() == TOPE_DIARIO_ALCANZADO) {
                    let instante = ahora.max(Utc::now());
                    let proximo = instante
                        .with_timezone(&Local)
                        .date_naive()
                        .succ_opt()
                        .and_then(|siguiente| inicio_del_dia_en_zona(siguiente, &Local).ok())
                        .unwrap_or_else(|| instante + Duration::hours(1));
                    escribir_trabajo(trabajo.id, "diferir el trabajo por tope diario", || {
                        self.indice.diferir_trabajo_tope(trabajo.id, TOPE_DIARIO_ALCANZADO, proximo)
                    })?;
                    return Ok(true);
                }
                let indisponible = error.downcast_ref::<ErrorDisponibilidad>().is_some();
                // El presupuesto agotado se reconoce en toda la cadena de causas, aunque alguna
                // capa le haya agregado contexto, y se registra con el texto exacto de la
                // constante: `reconstruccion::aprobar` reabre esos trabajos por igualdad.
                let sin_presupuesto =
                    error.chain().any(|causa| causa.to_string() == PRESUPUESTO_AGOTADO);
                let texto = if sin_presupuesto {
                    PRESUPUESTO_AGOTADO.to_owned()
                } else {
                    error_registrable(&error)
                };
                let fallo = Fallo {
                    texto: &texto,
                    indisponible,
                    validacion: es_error_de_validacion(&error),
                };
                escribir_trabajo(trabajo.id, "registrar el fallo del trabajo", || {
                    self.registrar_fallo(&trabajo, ahora, &fallo)
                })?;
                // Un objetivo cuya respuesta no pasó la validación y quedó en error definitivo se
                // omite: la fase puede cerrarse sin él. Cualquier otro error definitivo la detiene.
                self.avanzar_tras(&trabajo);
            }
        }
        Ok(true)
    }

    /// Avanza la reconstrucción del proyecto después de un trabajo suyo, terminado o fallido. Un
    /// error solo se anota: el trabajo ya quedó registrado.
    fn avanzar_tras(&self, trabajo: &Trabajo) {
        if es_reconstruccion(trabajo.tipo)
            && let Err(error) = self.avanzar_reconstruccion(&trabajo.proyecto)
        {
            tracing::error!(
                proyecto = %trabajo.proyecto,
                "No se pudo avanzar la reconstrucción: {error:#}"
            );
        }
    }

    /// Lanza `trabajos_simultaneos` hilos trabajadores: un turno cada 5 s por hilo. El bucle
    /// nunca termina por un error ni por un pánico: los anota y sigue con el turno siguiente.
    /// Con `1` hay un solo hilo y el comportamiento es el de siempre; con más, cada hilo toma
    /// trabajos que no chocan con los que ya van en curso (`Indice::tomar_trabajo`).
    pub fn correr(self: Arc<Self>) {
        let _ = self.correr_hasta(Arc::new(AtomicBool::new(false)));
    }

    /// Igual que `correr`, pero se detiene limpiamente en cuanto `detener` pasa a `true` y
    /// devuelve los manejadores para esperar a que los trabajos en curso terminen.
    pub fn correr_hasta(self: Arc<Self>, detener: Arc<AtomicBool>) -> Vec<thread::JoinHandle<()>> {
        let mut manejadores = Vec::new();
        for indice_hilo in 0..self.trabajos_simultaneos.max(1) {
            let escriba = Arc::clone(&self);
            let detener = Arc::clone(&detener);
            let resultado = thread::Builder::new()
                .name(format!("escriba-{indice_hilo}"))
                .spawn(move || {
                    while !detener.load(Ordering::Relaxed) {
                        let turno = panic::catch_unwind(AssertUnwindSafe(|| {
                            escriba.procesar_siguiente(Utc::now())
                        }));
                        match turno {
                            Ok(Ok(_)) => {}
                            Ok(Err(error)) => {
                                tracing::error!("Falló el trabajador del escriba: {error:#}")
                            }
                            Err(carga) => tracing::error!(
                                "El trabajador del escriba entró en pánico: {}",
                                mensaje_de_panico(carga.as_ref())
                            ),
                        }
                        for _ in 0..25 {
                            if detener.load(Ordering::Relaxed) {
                                break;
                            }
                            thread::sleep(DuracionStd::from_millis(200));
                        }
                    }
                });
            match resultado {
                Ok(manejador) => manejadores.push(manejador),
                Err(error) => tracing::error!("No se pudo iniciar el hilo del escriba: {error}"),
            }
        }
        manejadores
    }

    fn ejecutar_trabajo(&self, trabajo: &Trabajo, ahora: DateTime<Utc>) -> Result<Uso> {
        let presupuesto = if es_reconstruccion(trabajo.tipo) {
            Some(self.presupuesto_aprobado(&trabajo.proyecto)?)
        } else {
            None
        };
        let completar = |prompt: &str| {
            let fecha = ahora.max(Utc::now());
            ensure!(!self.tope_alcanzado(fecha, &[])?, TOPE_DIARIO_ALCANZADO);
            // El uso cuenta desde la primera aprobación, con los intentos fallidos incluidos.
            if let Some((desde, tokens)) = presupuesto {
                let uso = self.indice.uso_reconstruccion(&trabajo.proyecto, desde)?;
                ensure!(
                    uso.tokens_entrada.saturating_add(uso.tokens_salida) < tokens,
                    PRESUPUESTO_AGOTADO
                );
            }
            let respuesta = match self.completar_filtrado(prompt) {
                Ok(respuesta) => respuesta,
                Err(error) => {
                    if let Some(uso) = ErrorClaude::uso_en(&error) {
                        escribir_trabajo(trabajo.id, "registrar el uso del proveedor", || {
                            self.indice.registrar_uso(trabajo.id, fecha, uso)
                        })?;
                    }
                    return Err(error);
                }
            };
            // Se guarda antes de validar o escribir la respuesta, incluso si esos pasos fallan.
            escribir_trabajo(trabajo.id, "registrar el uso del proveedor", || {
                self.indice.registrar_uso(trabajo.id, fecha, &respuesta.uso)
            })?;
            Ok(respuesta)
        };
        match trabajo.tipo {
            TipoTrabajo::ProcesarActa => {
                self.procesar_acta_con(&trabajo.proyecto, &trabajo.objetivo, completar)
            }
            TipoTrabajo::Ficha => self.generar_ficha_con(&trabajo.proyecto, completar),
            TipoTrabajo::ReconstruirLectura => {
                let proyectos = self.proyectos_actuales()?;
                let configuracion = Self::proyecto(&proyectos, &trabajo.proyecto)?;
                self.leer_lote(configuracion, &trabajo.objetivo, completar)
            }
            // Cada prefijo de objetivo (`componente:`, `ficha`, `linea:`, `ideas:`,
            // `decisiones:`) se despacha aquí a su función de armado.
            TipoTrabajo::ReconstruirArmado => {
                let proyectos = self.proyectos_actuales()?;
                let configuracion = Self::proyecto(&proyectos, &trabajo.proyecto)?;
                let objetivo = trabajo.objetivo.as_str();
                match (objetivo, objetivo.split_once(':')) {
                    ("ficha", _) => self.armar_ficha(configuracion, completar),
                    (_, Some(("componente", componente))) => {
                        self.armar_componente(configuracion, componente, completar)
                    }
                    (_, Some(("linea", _))) => self.armar_linea(configuracion, objetivo, completar),
                    (_, Some(("ideas", _))) => self.armar_ideas(configuracion, objetivo, completar),
                    (_, Some(("decisiones", _))) => {
                        self.armar_decisiones(configuracion, objetivo, completar)
                    }
                    _ => bail!("objetivo de armado desconocido: {objetivo}"),
                }
            }
            // Va con las actas: no entra en `es_reconstruccion`, así que no cuenta para el
            // presupuesto de la reconstrucción ni espera detrás de ella.
            TipoTrabajo::ActualizarComponente => {
                let proyectos = self.proyectos_actuales()?;
                let configuracion = Self::proyecto(&proyectos, &trabajo.proyecto)?;
                self.actualizar_componente(configuracion, &trabajo.objetivo, completar)
            }
        }
    }

    /// Desde cuándo cuenta y cuántos tokens tiene la reconstrucción aprobada del proyecto.
    fn presupuesto_aprobado(&self, slug: &str) -> Result<(DateTime<Utc>, u64)> {
        match reconstruccion::cargar_plan(&self.datos, slug)? {
            Some(reconstruccion::Plan {
                aprobado: Some(desde),
                aprobado_tokens: Some(tokens),
                ..
            }) => Ok((desde, tokens)),
            _ => bail!("La reconstrucción de {slug} no está aprobada."),
        }
    }

    fn avanzar_reconstruccion(&self, slug: &str) -> Result<usize> {
        // Dos trabajadores que terminan a la vez no avanzan a la vez: el candado serializa el
        // cierre de fase y el encolado de la siguiente, para que nada se encole dos veces.
        let _candado = self.avance.lock().unwrap_or_else(|error| {
            tracing::error!("Se recuperó el candado del avance de reconstrucciones envenenado");
            error.into_inner()
        });
        // Mientras quede un trabajo de esta reconstrucción en curso, su fase no se cierra: el
        // trabajador que termine el último la encontrará sin ninguno en curso. Si este avance
        // falla, lo reintentan el arranque del servidor y el barrido periódico.
        if self.indice.trabajo_de_reconstruccion_en_curso(slug)? {
            return Ok(0);
        }
        let proyectos = self.proyectos_actuales()?;
        let configuracion = Self::proyecto(&proyectos, slug)?;
        reconstruccion::avanzar(&self.indice, configuracion, &self.datos)
    }

    /// Borra el plan, los hechos, los manifiestos y lo escrito por una reconstrucción terminada,
    /// para poder estimarla de nuevo sin duplicados. Conserva las actas, las conversaciones, los
    /// cambios que no son `reconstruido` y las ideas y decisiones que el usuario ya revisó
    /// (`revisada`). La ficha se borra solo si la corrida anterior la escribió.
    pub fn rehacer_reconstruccion(&self, proyecto: &ProyectoConfig) -> Result<Rehecho> {
        let slug = &proyecto.slug;
        let Some(plan) = reconstruccion::cargar_plan(&self.datos, slug)? else {
            bail!("No hay una reconstrucción de {slug} para rehacer.");
        };
        ensure!(
            plan.terminado.is_some(),
            "La reconstrucción de {slug} no terminó; no se rehace."
        );
        ensure!(
            !self.indice.trabajo_de_reconstruccion_en_curso(slug)?,
            "Hay un trabajo de reconstrucción de {slug} en curso; espera a que termine."
        );
        let autor = "reconstrucción";
        let mut rehecho = Rehecho::default();
        for (cambio, _) in self.biblioteca.listar_cambios(slug)? {
            if cambio.origen == Origen::Reconstruido {
                self.biblioteca.borrar_cambio(slug, &cambio.id, autor)?;
                self.indice.borrar_documento(&cambio.id)?;
                rehecho.cambios += 1;
            }
        }
        for (idea, _) in self.biblioteca.listar_ideas(slug)? {
            if idea.origen == Origen::Reconstruido && !idea.revisada {
                self.biblioteca.borrar_idea(slug, &idea.id, autor)?;
                self.indice.borrar_documento(&idea.id)?;
                rehecho.ideas += 1;
            }
        }
        for (decision, _) in self.biblioteca.listar_decisiones(slug)? {
            if decision.origen == Origen::Reconstruido && !decision.revisada {
                self.biblioteca.borrar_decision(slug, &decision.id, autor)?;
                self.indice.borrar_documento(&decision.id)?;
                rehecho.decisiones += 1;
            }
        }
        for (pagina, _) in self.biblioteca.listar_componentes(slug)? {
            // Se conservan las páginas que ya incorporaron cambios de actas en vivo.
            if pagina.origen == Origen::Reconstruido && pagina.incorporados.is_empty() {
                self.biblioteca
                    .borrar_componente(slug, &pagina.componente, autor)?;
                self.indice
                    .borrar_documento(&format!("COMP:{slug}:{}", pagina.componente))?;
                rehecho.componentes += 1;
            }
        }
        let ficha_escrita = reconstruccion::leer_manifiesto(&self.datos, slug, "ficha")?
            .is_some_and(|manifiesto| !manifiesto.escritos.is_empty());
        let ficha_revisada = match (
            self.biblioteca.leer_ficha(slug)?,
            self.biblioteca.leer_revision(slug)?,
        ) {
            (Some(ficha), revision) => revision
                .ficha_revisada_hash
                .as_deref()
                .is_some_and(|marca| marca == huella(&ficha)),
            _ => false,
        };
        if ficha_escrita && !ficha_revisada {
            self.biblioteca.borrar_ficha(slug, autor)?;
            self.indice.borrar_documento(&format!("FICHA:{slug}"))?;
            rehecho.ficha = true;
        }
        let carpeta = reconstruccion::carpeta(&self.datos, slug);
        std::fs::remove_dir_all(&carpeta)
            .with_context(|| format!("borrar la carpeta de la reconstrucción {}", carpeta.display()))?;
        self.indice.borrar_trabajos_de_reconstruccion(slug)?;
        Ok(rehecho)
    }

    /// Llama a `reconstruccion::avanzar` para cada proyecto configurado y devuelve cuántos
    /// trabajos encoló. Repara un plan que quedó sin trabajo vivo: el servidor se detuvo entre
    /// terminar un trabajo y avanzar, `avanzar` falló o el último trabajo de una fase se quedó sin
    /// reintentos. Los planes sin aprobar o terminados no encolan nada, y un proyecto con un
    /// trabajo de reconstrucción en curso tampoco avanza: no hay nada que reparar mientras hay
    /// trabajo vivo. Un proyecto que falla se anota y no detiene a los demás.
    pub fn avanzar_reconstrucciones(&self) -> Result<usize> {
        let mut encolados = 0;
        for proyecto in self.proyectos_actuales()? {
            match self.avanzar_reconstruccion(&proyecto.slug) {
                Ok(cantidad) => encolados += cantidad,
                Err(error) => tracing::error!(
                    proyecto = %proyecto.slug,
                    "No se pudo avanzar la reconstrucción: {error:#}"
                ),
            }
        }
        if encolados > 0 {
            tracing::info!(encolados, "Se encolaron trabajos de reconstrucción sin trabajo vivo");
        }
        Ok(encolados)
    }

    fn tope_alcanzado(
        &self,
        fecha: DateTime<Utc>,
        usos_por_registrar: &[(DateTime<Utc>, Uso)],
    ) -> Result<bool> {
        let dia = fecha.with_timezone(&Local).date_naive();
        let mut uso = self.indice.uso_del_dia(dia)?;
        for (_, adicional) in usos_por_registrar
            .iter()
            .filter(|(fecha, _)| fecha.with_timezone(&Local).date_naive() == dia)
        {
            sumar_uso(&mut uso, adicional);
        }
        Ok(uso.tokens_entrada.saturating_add(uso.tokens_salida) >= self.tope_tokens_diario)
    }

    fn proyectos_actuales(&self) -> Result<Vec<ProyectoConfig>> {
        let mut proyectos = cargar_proyectos(self.biblioteca.raiz())
            .context("No se pudieron cargar los proyectos del escriba")?;
        // El constructor también admite proyectos en memoria, como los consumidores que no usan
        // proyecto.toml. La configuración del disco siempre prevalece cuando existe.
        for anterior in &self.proyectos {
            if !proyectos
                .iter()
                .any(|proyecto| proyecto.slug == anterior.slug)
            {
                proyectos.push(anterior.clone());
            }
        }
        proyectos.sort_by(|a, b| a.slug.cmp(&b.slug));
        Ok(proyectos)
    }

    fn proyecto<'a>(proyectos: &'a [ProyectoConfig], slug: &str) -> Result<&'a ProyectoConfig> {
        proyectos
            .iter()
            .find(|proyecto| proyecto.slug == slug)
            .with_context(|| format!("no se encontró el proyecto {slug}"))
    }

    fn ubicar_conversacion(&self, acta: &Acta) -> Result<(Option<MaterialConversacion>, bool)> {
        // El vigilante deja las copias en `biblioteca/<slug>/conversaciones/<herramienta>/`: una
        // carpeta por proyecto, no una sola para todos.
        let dir = self.biblioteca.raiz().join(&acta.proyecto).join("conversaciones");
        // Sin sesión, una herramienta conocida busca solo entre sus propias copias: ligar el acta a
        // la conversación de otra herramienta sería adivinar la autoría. Una herramienta
        // desconocida, o un acta con sesión (la sesión ya identifica la copia), busca en todas.
        let herramienta = acta.agente.herramienta.as_str();
        let lectores: &[&str] = match acta.sesion {
            None if conversaciones::HERRAMIENTAS.contains(&herramienta) => std::slice::from_ref(&herramienta),
            _ => &conversaciones::HERRAMIENTAS,
        };
        let mut copias = Vec::new();
        for herramienta in lectores {
            copias.extend(conversaciones::listar_copias(&dir, herramienta)?);
        }
        let elegida = if let Some(sesion) = &acta.sesion {
            copias.into_iter().find(|(_, encabezado)| encabezado.sesion == *sesion)
        } else {
            let fin_minimo = acta.fecha - Duration::minutes(10);
            let candidatas: Vec<_> = copias
                .into_iter()
                .filter(|(_, encabezado)| {
                    esta_dentro_de(&acta.ubicacion.carpeta, &encabezado.cwd)
                        && encabezado.inicio <= acta.fecha
                        && encabezado.fin >= fin_minimo
                })
                .collect();
            if candidatas.len() > 1 {
                return Ok((None, true));
            }
            candidatas.into_iter().next()
        };
        let Some((ruta, _)) = elegida else {
            return Ok((None, false));
        };
        let (encabezado, cuerpo) = conversaciones::leer_copia(&ruta)?;
        Ok((Some(MaterialConversacion { encabezado, cuerpo }), false))
    }

    /// Acota una copia de conversación a los mensajes ocurridos después del acta anterior de
    /// esa misma conversación y hasta la fecha de este acta (con 5 s de margen), evitando
    /// mezclar trabajo de actas previas o trabajo posterior cuando el vigilante lee la sesión
    /// más tarde. No toca copias sin fechas reales (`UNIX_EPOCH`).
    fn acotar_conversacion_al_acta(
        &self,
        acta: &Acta,
        copia: &mut MaterialConversacion,
    ) -> Result<()> {
        let anclas = conversaciones::anclas_de_copia(&copia.cuerpo);
        if anclas.is_empty()
            || anclas
                .iter()
                .all(|&(_, fecha, _, _)| fecha == DateTime::UNIX_EPOCH)
        {
            return Ok(());
        }
        let hasta = acta.fecha + Duration::seconds(5);
        let actas = self.biblioteca.listar_actas(&acta.proyecto)?;
        let desde = actas
            .iter()
            .filter(|otra| otra.id != acta.id && otra.fecha < acta.fecha)
            .filter(|otra| match &otra.sesion {
                Some(sesion) => sesion == &copia.encabezado.sesion,
                None => {
                    otra.agente.herramienta == copia.encabezado.herramienta
                        && esta_dentro_de(&otra.ubicacion.carpeta, &copia.encabezado.cwd)
                        && otra.fecha >= copia.encabezado.inicio
                }
            })
            .map(|otra| otra.fecha)
            .max();

        let elegidas: Vec<_> = anclas
            .iter()
            .copied()
            .filter(|&(_, fecha, _, _)| fecha <= hasta && desde.is_none_or(|minima| fecha > minima))
            .collect();
        if !elegidas.is_empty() {
            let mut nuevo_cuerpo = String::new();
            for &(_, _, ini, fin) in &elegidas {
                nuevo_cuerpo.push_str(&copia.cuerpo[ini..fin]);
            }
            copia.cuerpo = nuevo_cuerpo.trim_end().to_owned();
            let corto_atras = desde.is_some()
                && anclas
                    .iter()
                    .any(|&(_, fecha, _, _)| desde.is_some_and(|minima| fecha <= minima));
            let corto_adelante = anclas.iter().any(|&(_, fecha, _, _)| fecha > hasta);
            let min_n = if corto_atras {
                elegidas.first().map_or(usize::MAX, |&(n, _, _, _)| n)
            } else {
                0
            };
            let max_n = if corto_adelante {
                elegidas.last().map_or(0, |&(n, _, _, _)| n)
            } else {
                usize::MAX
            };
            copia
                .encabezado
                .ediciones
                .retain(|edicion| edicion.n_mensaje >= min_n && edicion.n_mensaje <= max_n);
            copia
                .encabezado
                .pruebas
                .retain(|prueba| prueba.n_mensaje >= min_n && prueba.n_mensaje <= max_n);
        } else if desde.is_some() {
            copia.cuerpo.clear();
            copia.encabezado.ediciones.clear();
            copia.encabezado.pruebas.clear();
        }
        Ok(())
    }

    fn diff_del_cambio(
        &self,
        acta: &Acta,
        archivos: &[ArchivoTocado],
        proyectos: &[ProyectoConfig],
    ) -> String {
        // La carpeta del acta y la de la configuración pueden diferir en barras o mayúsculas:
        // se comparan normalizadas.
        let carpeta = normalizar(&acta.ubicacion.carpeta);
        let encontrado = proyectos
            .iter()
            .filter(|proyecto| proyecto.slug == acta.proyecto)
            .flat_map(|proyecto| {
                proyecto
                    .ubicaciones
                    .iter()
                    .map(move |ubicacion| (proyecto, ubicacion))
            })
            .find(|(_, ubicacion)| normalizar(&ubicacion.ruta) == carpeta)
            .or_else(|| {
                proyectos
                    .iter()
                    .flat_map(|proyecto| {
                        proyecto
                            .ubicaciones
                            .iter()
                            .map(move |ubicacion| (proyecto, ubicacion))
                    })
                    .find(|(_, ubicacion)| normalizar(&ubicacion.ruta) == carpeta)
            });
        let Some((proyecto, ubicacion)) = encontrado.filter(|(_, u)| u.tipo == "git") else {
            return String::new();
        };
        let del_proyecto = match compilar_globs(&proyecto.exclusiones) {
            Ok(globs) => globs,
            Err(error) => {
                tracing::warn!(
                    proyecto = %proyecto.slug,
                    "No se pudieron compilar las exclusiones del proyecto al leer el diff; se omite el diff: {error:#}"
                );
                return String::new();
            }
        };
        let raiz = PathBuf::from(&ubicacion.ruta);
        let Ok(estado) = git::estado(&raiz) else {
            return String::new();
        };
        let diff_archivos: Vec<_> = archivos
            .iter()
            .filter(|archivo| archivo_sucio(&estado.sucios, &archivo.ruta))
            .filter(|archivo| {
                ruta_absoluta(&raiz, &archivo.ruta).is_some_and(|ruta| {
                    !self.exclusiones.excluida(&ruta)
                        && !proyecto_excluye(&del_proyecto, Some(ubicacion), &ruta)
                })
            })
            .map(|archivo| archivo.ruta.clone())
            .collect();
        if diff_archivos.is_empty() {
            return String::new();
        }
        let Ok(diff) = git::diff(&raiz, &diff_archivos) else {
            return String::new();
        };
        let filtrado = Filtro::nuevo().filtrar(&diff).texto;
        recortar(&filtrado, LIMITE_DIFF)
    }

    /// Indexa un cambio ya guardado y registra sus archivos. Las dos operaciones son upserts:
    /// repetirlas no duplica nada.
    pub(crate) fn indexar_cambio(&self, cambio: &Cambio, cuerpo: &str) -> Result<()> {
        self.indice.indexar(&doc_de_cambio(cambio, cuerpo))?;
        self.indice.registrar_archivos(
            &cambio.id,
            &cambio.proyecto,
            &cambio.archivos,
            &cambio.fecha.to_rfc3339(),
        )
    }

    fn completar_filtrado(&self, instrucciones: &str) -> Result<Respuesta> {
        let instrucciones = Filtro::nuevo().filtrar(instrucciones).texto;
        self.proveedor.completar(&instrucciones)
    }

    fn registrar_fallo(&self, trabajo: &Trabajo, ahora: DateTime<Utc>, fallo: &Fallo) -> Result<()> {
        let error = fallo.texto;
        // Sin presupuesto, reintentar no sirve: el trabajo queda en error hasta que
        // `reconstruccion::aprobar` lo reabra con más tokens.
        if error == PRESUPUESTO_AGOTADO {
            return self.indice.fallar_trabajo(trabajo.id, PRESUPUESTO_AGOTADO, None);
        }
        // Este es el fallo número `intentos + 1`. Los fallos 1 a 5 programan un reintento con la
        // espera correspondiente; el sexto no tiene espera y deja el trabajo en error.
        // La espera corre desde el momento real del fallo: un proveedor lento no debe consumirla.
        let ahora = ahora.max(Utc::now());
        if fallo.indisponible {
            return self.indice.diferir_trabajo_disponibilidad(
                trabajo.id, error, ahora, ahora + Duration::minutes(ESPERA_DISPONIBILIDAD_MINUTOS),
            );
        }
        // En la reconstrucción, una respuesta que no pasa la validación suele volver a fallar
        // igual: se reintenta una sola vez, con la primera espera. Si el fallo anterior del
        // trabajo también fue de validación, queda en error definitivo (como mucho cuatro
        // llamadas por objetivo).
        let validacion = fallo.validacion && es_reconstruccion(trabajo.tipo);
        if validacion
            && self
                .indice
                .error_de_trabajo(trabajo.id)?
                .is_some_and(|anterior| anterior.contains(FALLO_VALIDACION))
        {
            return self.indice.fallar_trabajo(trabajo.id, error, None);
        }
        let proximo = ESPERAS_REINTENTO_MINUTOS
            .get(trabajo.intentos as usize)
            .map(|&minutos| if validacion { ESPERAS_REINTENTO_MINUTOS[0] } else { minutos })
            .map(|minutos| ahora + Duration::minutes(minutos));
        self.indice.fallar_trabajo(trabajo.id, error, proximo)
    }

    fn documentos_ficha(
        &self,
        proyecto: &ProyectoConfig,
    ) -> Result<(Vec<Value>, HashSet<String>)> {
        let del_proyecto = compilar_globs(&proyecto.exclusiones)
            .with_context(|| format!("compilar exclusiones del proyecto {}", proyecto.slug))?;
        let mut documentos = Vec::new();
        let mut referencias = HashSet::new();
        for especificado in &proyecto.documentos_ficha {
            for (ubicacion, ruta) in rutas_documento(proyecto, especificado) {
                let ruta = limpiar_ruta_lexica(&ruta);
                if self.exclusiones.excluida(&ruta)
                    || proyecto_excluye(&del_proyecto, ubicacion, &ruta)
                {
                    continue;
                }
                let id = format!("doc:{}", normalizar(&ruta.to_string_lossy()));
                if referencias.contains(&id) {
                    continue;
                }
                let Some(documento) = self.indice.obtener(&id)? else {
                    continue;
                };
                let texto = Filtro::nuevo().filtrar(&documento.cuerpo).texto;
                documentos.push(json!({
                    "referencia": id,
                    "ruta": documento.ruta,
                    "titulo": documento.titulo,
                    "contenido": recortar(&texto, LIMITE_DOCUMENTO_FICHA),
                }));
                referencias.insert(id);
            }
        }
        Ok((documentos, referencias))
    }
}

/// Lo que `registrar_fallo` necesita saber de un fallo.
struct Fallo<'a> {
    /// El error tal como se guarda en el trabajo.
    texto: &'a str,
    /// El proveedor no estaba disponible: se espera sin gastar un intento.
    indisponible: bool,
    /// La respuesta no pasó la validación tras la corrección (`ErrorValidacion`).
    validacion: bool,
}

/// Inicio del texto de `ErrorValidacion`. Se busca en el error guardado de un trabajo para saber
/// si su fallo fue de validación: el escriba, para decidir si el fallo anterior también lo fue, y
/// la reconstrucción, para omitir solo los objetivos cuya respuesta no pasó la validación.
pub const FALLO_VALIDACION: &str = "la respuesta no pasó la validación tras dos intentos";

/// Caracteres de la respuesta anterior que entran en el prompt de corrección.
pub const LIMITE_RESPUESTA_CORRECCION: usize = 6_000;

/// La respuesta del modelo no pasó la validación ni con la corrección. Se reconoce en la cadena de
/// causas con `es_error_de_validacion`.
#[derive(Debug)]
pub struct ErrorValidacion {
    /// El error de validación de la segunda respuesta.
    pub detalle: String,
}

impl fmt::Display for ErrorValidacion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{FALLO_VALIDACION}: {}", self.detalle)
    }
}

impl std::error::Error for ErrorValidacion {}

/// Si `error`, o alguna de sus causas, es un `ErrorValidacion`.
pub fn es_error_de_validacion(error: &anyhow::Error) -> bool {
    error.chain().any(|causa| causa.is::<ErrorValidacion>())
}

/// Pide y valida una respuesta. Si la primera no pasa, pide una corrección que le muestra al
/// modelo su respuesta anterior y el error; si la segunda tampoco pasa, devuelve un
/// `ErrorValidacion`.
pub(crate) fn completar_validado<T>(
    instrucciones: &str,
    cierre: &str,
    mut completar: impl FnMut(&str) -> Result<Respuesta>,
    validar: impl Fn(&str) -> Result<T>,
) -> Result<(T, Uso)> {
    let mut prompt = instrucciones.to_owned();
    let mut uso_acumulado = uso_vacio();
    for intento in 0..2 {
        let respuesta = completar(&prompt)?;
        sumar_uso(&mut uso_acumulado, &respuesta.uso);
        match validar(&respuesta.texto) {
            Ok(valor) => return Ok((valor, uso_acumulado)),
            Err(error) if intento == 0 => {
                prompt.push_str(&texto_de_correccion(&respuesta.texto, &error, cierre));
            }
            Err(error) => {
                return Err(ErrorValidacion {
                    detalle: format!("{error:#}"),
                }
                .into());
            }
        }
    }
    unreachable!("se realizan como máximo dos intentos de redacción")
}

/// Lo que se agrega al prompt para pedir la corrección: la respuesta anterior (filtrada y
/// recortada a `LIMITE_RESPUESTA_CORRECCION` caracteres), el error de validación y el cierre.
/// Sin la respuesta anterior el modelo no ve qué hizo mal: cada llamada empieza de cero.
fn texto_de_correccion(anterior: &str, error: &anyhow::Error, cierre: &str) -> String {
    let anterior = Filtro::nuevo().filtrar(anterior).texto;
    let largo = anterior.chars().count();
    let mut texto = String::from("\n\nTu respuesta anterior fue:\n");
    if largo > LIMITE_RESPUESTA_CORRECCION {
        texto.extend(anterior.chars().take(LIMITE_RESPUESTA_CORRECCION));
        let _ = write!(
            texto,
            "\n[respuesta recortada: se muestran sus primeros {LIMITE_RESPUESTA_CORRECCION} de {largo} caracteres]"
        );
    } else {
        texto.push_str(&anterior);
    }
    let _ = write!(
        texto,
        "\n\nLa respuesta anterior no pasó la validación: {error:#}. {cierre}"
    );
    texto
}

fn error_registrable(error: &anyhow::Error) -> String {
    // Se conserva la cadena de causas y se filtra antes de recortar para no partir un secreto.
    let texto = Filtro::nuevo().filtrar(&format!("{error:#}")).texto;
    recortar_a(&texto, LIMITE_ERROR)
}

/// Reintenta una escritura del trabajador una vez si ocurre un fallo pasajero del índice.
fn escribir_trabajo(id: i64, que: &str, mut operacion: impl FnMut() -> Result<()>) -> Result<()> {
    let Err(primero) = operacion() else {
        return Ok(());
    };
    tracing::error!("No se pudo {que} (trabajo {id}): {primero:#}. Se reintenta una vez.");
    operacion()
        .inspect_err(|segundo| tracing::error!("Falló el reintento de {que} (trabajo {id}): {segundo:#}"))
        .with_context(|| format!("no se pudo {que} (trabajo {id})"))
}

fn mensaje_de_panico(carga: &(dyn std::any::Any + Send)) -> String {
    carga
        .downcast_ref::<&str>()
        .map(|mensaje| (*mensaje).to_owned())
        .or_else(|| carga.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "sin mensaje".to_owned())
}

/// Recorta a `maximo` caracteres contando la marca de recorte, que `secretos::recortar` agrega
/// después del límite.
fn recortar_a(texto: &str, maximo: usize) -> String {
    if texto.chars().count() <= maximo {
        return texto.to_owned();
    }
    let conservar = maximo.saturating_sub(MARCA_RECORTE.chars().count());
    let mut recortado: String = texto.chars().take(conservar).collect();
    recortado.push_str(MARCA_RECORTE);
    recortado
}

fn proyecto_excluye(
    del_proyecto: &GlobSet,
    ubicacion: Option<&UbicacionConfig>,
    ruta: &Path,
) -> bool {
    let absoluta = ruta.to_string_lossy();
    del_proyecto.is_match(normalizar(&absoluta))
        || ubicacion
            .is_some_and(|ubicacion| del_proyecto.is_match(normalizar(&relativa(ubicacion, &absoluta))))
}

fn limpiar_ruta_lexica(ruta: &Path) -> PathBuf {
    let mut salida = PathBuf::new();
    for componente in ruta.components() {
        match componente {
            Component::CurDir => {}
            Component::ParentDir => {
                if !salida.pop() {
                    salida.push(componente.as_os_str());
                }
            }
            otro => salida.push(otro.as_os_str()),
        }
    }
    salida
}

fn rutas_documento<'a>(
    proyecto: &'a ProyectoConfig,
    especificado: &str,
) -> Vec<(Option<&'a UbicacionConfig>, PathBuf)> {
    let especificado = PathBuf::from(especificado);
    if especificado.is_absolute() {
        let ubicacion = proyecto
            .ubicaciones
            .iter()
            .find(|u| esta_dentro_de(&u.ruta, &especificado.to_string_lossy()));
        return vec![(ubicacion, especificado)];
    }
    proyecto
        .ubicaciones
        .iter()
        .map(|ubicacion| (Some(ubicacion), PathBuf::from(&ubicacion.ruta).join(&especificado)))
        .collect()
}

pub(crate) fn uso_vacio() -> Uso {
    Uso {
        tokens_entrada: 0,
        tokens_salida: 0,
        costo_usd: None,
    }
}

fn es_reconstruccion(tipo: TipoTrabajo) -> bool {
    matches!(tipo, TipoTrabajo::ReconstruirLectura | TipoTrabajo::ReconstruirArmado)
}

fn sumar_uso(total: &mut Uso, uso: &Uso) {
    total.tokens_entrada = total.tokens_entrada.saturating_add(uso.tokens_entrada);
    total.tokens_salida = total.tokens_salida.saturating_add(uso.tokens_salida);
    total.costo_usd = match (total.costo_usd, uso.costo_usd) {
        (Some(a), Some(b)) => Some(a + b),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };
}
