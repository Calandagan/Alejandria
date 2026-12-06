//! El escriba: convierte cada acta en una entrada de cambio con una IA barata, bajo la regla del
//! notario (nada entra sin una fuente que se pueda comprobar).
//!
//! Todo lo que se puede calcular sin el modelo (archivos, pruebas, ubicación, autoría) lo arma
//! `campos`; el modelo solo redacta título, cuerpo y componentes, y `notario` valida su respuesta.

pub mod campos;
pub mod instrucciones;
pub mod notario;
mod proceso;
pub mod proveedor;

use std::collections::HashSet;
use std::panic::{self, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::Duration as DuracionStd;

use anyhow::{Context, Result, anyhow, bail, ensure};
use chrono::{DateTime, Duration, Local, Utc};
use serde_json::{Value, json};

use crate::biblioteca::Biblioteca;
use crate::conversaciones;
use crate::git;
use crate::indice::{Indice, TipoTrabajo, Trabajo, Uso};
use crate::modelo::{Acta, ArchivoTocado, Cambio, Origen, id_cambio_de_acta};
use crate::proyectos::{ProyectoConfig, cargar_proyectos, esta_dentro_de, normalizar};
use crate::servicio::herramientas::{doc_de_cambio, doc_de_ficha};
use crate::secretos::{Exclusiones, Filtro, recortar};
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
const CIERRE_CORRECCION_CAMBIO: &str = "Corrígela y devuelve solo el JSON solicitado, sin bloque de código.";
const CIERRE_CORRECCION_FICHA: &str =
    "Corrígela y devuelve solo la ficha en Markdown, sin bloque de código ni texto adicional.";
const TOPE_DIARIO_ALCANZADO: &str = "Se alcanzó el tope diario de tokens del escriba.";

pub struct Escriba {
    pub biblioteca: Biblioteca,
    pub indice: Indice,
    pub proyectos: Vec<ProyectoConfig>,
    pub proveedor: Arc<dyn Proveedor>,
    pub tope_tokens_diario: u64,
    pub exclusiones: Exclusiones,
}

impl Escriba {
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
            return Ok(uso_vacio());
        }

        let proyectos = self.proyectos_actuales()?;
        let configuracion = Self::proyecto(&proyectos, proyecto)?;
        let (conversacion, conversacion_no_identificada) = self.ubicar_conversacion(&acta)?;
        let archivos = armar_archivos(&acta, conversacion.as_ref());
        let (verificacion, pruebas_material) = armar_verificacion(&acta, conversacion.as_ref());
        let referencias = referencias_validas(&acta, conversacion.as_ref());
        let diff = self.diff_del_cambio(&acta, &archivos, &proyectos);
        let (ediciones, ediciones_omitidas) = ediciones_material(&acta, conversacion.as_ref());
        let pruebas_omitidas = verificacion.pruebas.len().saturating_sub(pruebas_material.len());
        let mut acta_para_modelo = acta.clone();
        acta_para_modelo.archivos_declarados.clear();
        acta_para_modelo.archivos_git.clear();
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
        let instrucciones = format!(
            "{}\n\nMaterial de la acta:\n{}",
            instrucciones::ACTA,
            serde_json::to_string_pretty(&material)?
        );
        let (redaccion, uso) = completar_validado(
            &instrucciones,
            CIERRE_CORRECCION_CAMBIO,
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
        Ok(uso)
    }

    pub fn generar_ficha(&self, proyecto: &str) -> Result<Uso> {
        let inicio = Utc::now();
        ensure!(!self.tope_alcanzado(inicio, &[])?, TOPE_DIARIO_ALCANZADO);
        let mut usos = Vec::new();
        let resultado = self.generar_ficha_con(proyecto, |prompt| {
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
        });
        if !usos.is_empty() {
            let error = resultado.as_ref().err().map(error_registrable);
            self.indice.registrar_ficha_directa(proyecto, inicio, &usos, error.as_deref())?;
        }
        resultado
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
        let instrucciones = format!(
            "{}\n\nDocumentación disponible:\n{}",
            instrucciones::FICHA,
            serde_json::to_string_pretty(&material)?
        );
        let (texto, uso) =
            completar_validado(&instrucciones, CIERRE_CORRECCION_FICHA, completar, |texto| {
                validar_ficha(texto, &referencias)
            })?;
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
                if esta_vieja && trabajo.esperas_frescura < MAX_ESPERAS_FRESCURA {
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
            Ok((false, _)) => escribir_trabajo(trabajo.id, "marcar el trabajo como terminado", || {
                self.indice.terminar_trabajo(trabajo.id, &uso_vacio())
            })?,
            Err(error) => {
                let indisponible = error.downcast_ref::<ErrorDisponibilidad>().is_some();
                let texto = error_registrable(&error);
                escribir_trabajo(trabajo.id, "registrar el fallo del trabajo", || {
                    self.registrar_fallo(&trabajo, ahora, &texto, indisponible)
                })?;
            }
        }
        Ok(true)
    }

    /// Lanza el hilo del trabajador: un turno cada 5 s. El bucle nunca termina por un error ni
    /// por un pánico: los anota y sigue con el turno siguiente.
    pub fn correr(self: Arc<Self>) {
        let resultado = thread::Builder::new()
            .name("escriba".into())
            .spawn(move || loop {
                let turno = panic::catch_unwind(AssertUnwindSafe(|| self.procesar_siguiente(Utc::now())));
                match turno {
                    Ok(Ok(_)) => {}
                    Ok(Err(error)) => tracing::error!("Falló el trabajador del escriba: {error:#}"),
                    Err(carga) => tracing::error!(
                        "El trabajador del escriba entró en pánico: {}",
                        mensaje_de_panico(carga.as_ref())
                    ),
                }
                thread::sleep(DuracionStd::from_secs(5));
            });
        if let Err(error) = resultado {
            tracing::error!("No se pudo iniciar el hilo del escriba: {error}");
        }
    }

    fn ejecutar_trabajo(&self, trabajo: &Trabajo, ahora: DateTime<Utc>) -> Result<Uso> {
        let completar = |prompt: &str| {
            let fecha = ahora.max(Utc::now());
            ensure!(!self.tope_alcanzado(fecha, &[])?, TOPE_DIARIO_ALCANZADO);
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
        }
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
        let lectores: &[&str] = match (acta.sesion.is_some(), acta.agente.herramienta.as_str()) {
            (false, "codex") => &["codex"],
            (false, "claude_code") => &["claude_code"],
            _ => &["claude_code", "codex"],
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

    fn diff_del_cambio(
        &self,
        acta: &Acta,
        archivos: &[ArchivoTocado],
        proyectos: &[ProyectoConfig],
    ) -> String {
        // La carpeta del acta y la de la configuración pueden diferir en barras o mayúsculas:
        // se comparan normalizadas.
        let carpeta = normalizar(&acta.ubicacion.carpeta);
        let ubicacion = proyectos
            .iter()
            .flat_map(|proyecto| proyecto.ubicaciones.iter())
            .find(|ubicacion| normalizar(&ubicacion.ruta) == carpeta);
        let Some(ubicacion) = ubicacion.filter(|ubicacion| ubicacion.tipo == "git") else {
            return String::new();
        };
        let raiz = PathBuf::from(&ubicacion.ruta);
        let Ok(estado) = git::estado(&raiz) else {
            return String::new();
        };
        let diff_archivos: Vec<_> = archivos
            .iter()
            .filter(|archivo| archivo_sucio(&estado.sucios, &archivo.ruta))
            .filter(|archivo| {
                ruta_absoluta(&raiz, &archivo.ruta)
                    .is_some_and(|ruta| !self.exclusiones.excluida(&ruta))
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
    fn indexar_cambio(&self, cambio: &Cambio, cuerpo: &str) -> Result<()> {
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

    fn registrar_fallo(
        &self,
        trabajo: &Trabajo,
        ahora: DateTime<Utc>,
        error: &str,
        indisponible: bool,
    ) -> Result<()> {
        // Este es el fallo número `intentos + 1`. Los fallos 1 a 5 programan un reintento con la
        // espera correspondiente; el sexto no tiene espera y deja el trabajo en error.
        // La espera corre desde el momento real del fallo: un proveedor lento no debe consumirla.
        let ahora = ahora.max(Utc::now());
        if indisponible {
            return self.indice.diferir_trabajo_disponibilidad(
                trabajo.id, error, ahora, ahora + Duration::minutes(ESPERA_DISPONIBILIDAD_MINUTOS),
            );
        }
        let proximo = ESPERAS_REINTENTO_MINUTOS.get(trabajo.intentos as usize)
            .map(|&minutos| ahora + Duration::minutes(minutos));
        self.indice.fallar_trabajo(trabajo.id, error, proximo)
    }

    fn documentos_ficha(
        &self,
        proyecto: &ProyectoConfig,
    ) -> Result<(Vec<Value>, HashSet<String>)> {
        let mut documentos = Vec::new();
        let mut referencias = HashSet::new();
        for especificado in &proyecto.documentos_ficha {
            for ruta in rutas_documento(proyecto, especificado) {
                if self.exclusiones.excluida(&ruta) {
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

/// Pide y valida una respuesta, con una corrección que incluye el primer error de validación.
fn completar_validado<T>(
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
                prompt.push_str("\n\nLa respuesta anterior no pasó la validación: ");
                prompt.push_str(&format!("{error:#}"));
                prompt.push_str(". ");
                prompt.push_str(cierre);
            }
            Err(error) => bail!("la respuesta no pasó la validación tras dos intentos: {error:#}"),
        }
    }
    unreachable!("se realizan como máximo dos intentos de redacción")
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

fn rutas_documento(proyecto: &ProyectoConfig, especificado: &str) -> Vec<PathBuf> {
    let especificado = PathBuf::from(especificado);
    if especificado.is_absolute() {
        return vec![especificado];
    }
    proyecto
        .ubicaciones
        .iter()
        .map(|ubicacion| PathBuf::from(&ubicacion.ruta).join(&especificado))
        .collect()
}

fn uso_vacio() -> Uso {
    Uso {
        tokens_entrada: 0,
        tokens_salida: 0,
        costo_usd: None,
    }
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
