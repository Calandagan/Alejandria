//! Línea de tiempo reconstruida: el modelo agrupa en cambios los hechos `cambio` de un mes y el
//! código deriva sin él los metadatos de cada cambio (agente, ubicación, archivos, verificación
//! y commits) a partir de las referencias que cita.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::slice;

use anyhow::{Context, Result, anyhow, ensure};
use chrono::{Datelike, NaiveDate};
use serde::Deserialize;

use super::armado::{fuentes_de, hechos_del_objetivo};
use super::lectura::{validar_componentes, validar_titulo};
use super::{
    EstadoManifiesto, Fase, Manifiesto, cargar_hechos, esta_armado, guardar_manifiesto,
    hechos_en_texto, leer_manifiesto,
};
use crate::conversaciones::{EncabezadoCopia, leer_copia};
use crate::documento::huella;
use crate::escriba::campos::ruta_relativa;
use crate::escriba::notario::{citas_en, citas_en_orden, quitar_envoltorio_codigo};
use crate::escriba::proveedor::Respuesta;
use crate::escriba::{
    Escriba, clasificar_prueba, completar_validado, instrucciones, uso_vacio, validar_redaccion,
};
use crate::git::{self, CommitLog};
use crate::indice::Uso;
use crate::modelo::{
    Agente, ArchivoTocado, Cambio, EstadoIntegracion, FuenteArchivo, Origen, Prueba, Ubicacion,
    Verificacion,
};
use crate::proyectos::{ProyectoConfig, UbicacionConfig, normalizar, ubicacion_de};

/// Máximo de cambios que puede devolver el armado de un objetivo `linea:`.
pub const MAX_CAMBIOS_POR_OBJETIVO: usize = 60;
/// Herramienta del agente de un cambio cuyas citas no la determinan.
const HERRAMIENTA_DESCONOCIDA: &str = "desconocido";
/// Carpeta de un cambio que no cita conversaciones con un cwd común ni commits ubicados.
const CARPETA_DESCONOCIDA: &str = "desconocida";

#[derive(Deserialize)]
struct RespuestaLinea {
    cambios: Vec<CambioPropuesto>,
}

/// Un cambio tal como lo propone el modelo, antes de validarlo.
#[derive(Deserialize)]
struct CambioPropuesto {
    fecha: String,
    titulo: String,
    texto: String,
    #[serde(default)]
    componentes: Vec<String>,
    #[serde(default)]
    pendiente: Option<String>,
}

/// Un cambio de la respuesta ya validado.
struct CambioValidado {
    fecha: NaiveDate,
    titulo: String,
    texto: String,
    componentes: Vec<String>,
    pendiente: String,
    /// Las referencias que cita el texto, en el orden en que aparecen. Los metadatos se derivan
    /// solo de ellas: el pendiente dice lo que falta, no lo que se hizo.
    citas: Vec<String>,
    /// Todas las referencias del cambio, las del texto y las del pendiente, ordenadas.
    fuentes: Vec<String>,
}

impl Escriba {
    /// Arma la línea del objetivo `linea:<AAAA-MM>` (o `linea:<AAAA-MM>:<p>`): el modelo agrupa
    /// en cambios los hechos que `objetivos_de_fase` le asigna, cada cambio se valida contra las
    /// referencias de esos hechos y sus metadatos se derivan de lo que cita. Lo que un intento
    /// anterior alcanzó a escribir se borra antes de escribir los cambios nuevos.
    pub(crate) fn armar_linea(
        &self,
        proyecto: &ProyectoConfig,
        objetivo: &str,
        completar: impl FnMut(&str) -> Result<Respuesta>,
    ) -> Result<Uso> {
        // Si un intento anterior alcanzó a terminar el objetivo, no se paga otra línea.
        if esta_armado(&self.datos, &proyecto.slug, objetivo)? {
            return Ok(uso_vacio());
        }
        let mes = mes_del_objetivo(objetivo)?;
        let hechos = cargar_hechos(&self.datos, &proyecto.slug)?;
        let suyos = hechos_del_objetivo(Fase::Linea, objetivo, &hechos, proyecto)
            .with_context(|| format!("el objetivo {objetivo} no tiene hechos para armar su línea"))?;
        let refs = fuentes_de(&suyos);
        let idioma = self.idioma_actual();
        let prompt = format!(
            "{}\n\nProyecto: {}\nMes: {}\n\nComponentes del proyecto:\n{}\n\nHechos del mes:\n{}",
            instrucciones::linea(idioma),
            proyecto.nombre,
            mes.format("%Y-%m"),
            serde_json::to_string(&proyecto.componentes)?,
            hechos_en_texto(&suyos),
        );
        let (validados, uso) = completar_validado(
            &prompt,
            instrucciones::cierre_correccion_cambio(idioma),
            completar,
            |texto| validar_cambios(texto, &refs, &proyecto.componentes, mes),
        )?;
        let mut material = Material::nuevo(self.biblioteca.raiz(), proyecto);
        let cambios: Vec<(Cambio, String)> = validados
            .into_iter()
            .enumerate()
            .map(|(posicion, validado)| material.derivar(validado, posicion + 1, objetivo))
            .collect();

        // Un reintento no duplica: lo que dejó escrito un intento anterior sale de la biblioteca
        // y del índice antes de escribir lo nuevo.
        if let Some(anterior) = leer_manifiesto(&self.datos, &proyecto.slug, objetivo)? {
            for id in &anterior.escritos {
                self.biblioteca
                    .borrar_cambio(&proyecto.slug, id, &self.proveedor.nombre())?;
                self.indice.borrar_documento(id)?;
            }
        }
        let escritos: Vec<String> = cambios.iter().map(|(cambio, _)| cambio.id.clone()).collect();
        let en_progreso = Manifiesto {
            objetivo: objetivo.to_owned(),
            estado: EstadoManifiesto::EnProgreso,
            escritos: escritos.clone(),
        };
        guardar_manifiesto(&self.datos, &proyecto.slug, &en_progreso)?;
        for (cambio, cuerpo) in &cambios {
            self.biblioteca
                .guardar_cambio(cambio, cuerpo, &self.proveedor.nombre())?;
            self.indexar_cambio(cambio, cuerpo)?;
        }
        self.cerrar_objetivo(proyecto, objetivo.to_owned(), escritos)?;
        Ok(uso)
    }
}

/// Id del cambio número `indice` (desde 1, su posición en la respuesta) que el armado de
/// `objetivo` escribe en `fecha`. Depende solo de esos tres datos.
pub fn id_reconstruido(fecha: NaiveDate, indice: usize, objetivo: &str) -> String {
    format!("C-{}-{:06}-{}", fecha.format("%Y%m%d"), indice, &huella(objetivo)[..4])
}

/// El primer día del mes de un objetivo `linea:<AAAA-MM>` o `linea:<AAAA-MM>:<p>`.
fn mes_del_objetivo(objetivo: &str) -> Result<NaiveDate> {
    objetivo
        .strip_prefix("linea:")
        .and_then(|resto| resto.split(':').next())
        .and_then(|mes| NaiveDate::parse_from_str(&format!("{mes}-01"), "%Y-%m-%d").ok())
        .with_context(|| format!("objetivo de línea inválido: {objetivo}"))
}

/// Valida la respuesta del armado de la línea del mes que empieza en `mes` y devuelve sus
/// cambios: entre 1 y `MAX_CAMBIOS_POR_OBJETIVO`, cada uno con una fecha de ese mes, un título
/// breve de una línea sin citas, un texto que cumple la regla del notario con `refs` y cita al
/// menos una de ellas, componentes de la lista y un pendiente vacío o que también la cumple.
fn validar_cambios(
    texto: &str,
    refs: &HashSet<String>,
    componentes: &[String],
    mes: NaiveDate,
) -> Result<Vec<CambioValidado>> {
    let respuesta: RespuestaLinea = serde_json::from_str(quitar_envoltorio_codigo(texto))
        .context("la respuesta del proveedor no es un JSON de cambios válido")?;
    let cantidad = respuesta.cambios.len();
    ensure!(cantidad >= 1, "la respuesta no trae ningún cambio");
    ensure!(
        cantidad <= MAX_CAMBIOS_POR_OBJETIVO,
        "la respuesta trae {cantidad} cambios y el máximo es {MAX_CAMBIOS_POR_OBJETIVO}"
    );
    respuesta
        .cambios
        .into_iter()
        .enumerate()
        .map(|(indice, propuesto)| validar_cambio(indice + 1, propuesto, refs, componentes, mes))
        .collect()
}

fn validar_cambio(
    numero: usize,
    propuesto: CambioPropuesto,
    refs: &HashSet<String>,
    componentes: &[String],
    mes: NaiveDate,
) -> Result<CambioValidado> {
    let fecha = NaiveDate::parse_from_str(&propuesto.fecha, "%Y-%m-%d")
        .with_context(|| format!("el cambio {numero} tiene una fecha inválida: {}", propuesto.fecha))?;
    ensure!(
        (fecha.year(), fecha.month()) == (mes.year(), mes.month()),
        "el cambio {numero} tiene una fecha fuera del mes {}: {fecha}",
        mes.format("%Y-%m")
    );
    let cual = format!("cambio {numero}");
    validar_titulo(&propuesto.titulo, &cual)?;
    let texto = propuesto.texto.trim().to_owned();
    validar_redaccion(&texto, refs)
        .map_err(|error| anyhow!("el texto del cambio {numero}: {error}"))?;
    let citas = citas_en_orden(&texto, refs);
    ensure!(!citas.is_empty(), "el cambio {numero} no cita ninguna referencia de sus hechos");
    validar_componentes(&propuesto.componentes, componentes, &cual)?;
    let mut fuentes: BTreeSet<String> = citas.iter().cloned().collect();
    let pendiente = propuesto.pendiente.unwrap_or_default().trim().to_owned();
    if !pendiente.is_empty() {
        validar_redaccion(&pendiente, refs)
            .map_err(|error| anyhow!("el pendiente del cambio {numero}: {error}"))?;
        fuentes.extend(citas_en(&pendiente, refs));
    }
    Ok(CambioValidado {
        fecha,
        titulo: propuesto.titulo,
        texto,
        componentes: propuesto.componentes,
        pendiente,
        citas,
        fuentes: fuentes.into_iter().collect(),
    })
}

/// Lo que citan las referencias de un cambio.
#[derive(Default)]
struct Citado {
    /// Los mensajes citados de cada sesión `(herramienta, sesión)`.
    sesiones: BTreeMap<(String, String), BTreeSet<usize>>,
    /// Los hashes de los `commit:` citados, en el orden en que aparecen.
    commits: Vec<String>,
}

impl Citado {
    fn de(citas: &[String]) -> Self {
        let mut citado = Citado::default();
        for cita in citas {
            if let Some(hash) = cita.strip_prefix("commit:") {
                citado.commits.push(hash.to_owned());
            } else if let Some((herramienta, sesion, mensaje)) = mensaje_citado(cita) {
                citado
                    .sesiones
                    .entry((herramienta.to_owned(), sesion.to_owned()))
                    .or_default()
                    .insert(mensaje);
            }
        }
        citado
    }

    /// La herramienta de las conversaciones citadas, si todas son de la misma.
    fn herramienta(&self) -> Option<&str> {
        let mut herramientas = self.sesiones.keys().map(|(herramienta, _)| herramienta.as_str());
        let primera = herramientas.next()?;
        herramientas.all(|otra| otra == primera).then_some(primera)
    }
}

/// `(herramienta, sesión, mensaje)` de una referencia `conv:<h>:<s>#m<n>`.
fn mensaje_citado(cita: &str) -> Option<(&str, &str, usize)> {
    let (herramienta, resto) = cita.strip_prefix("conv:")?.split_once(':')?;
    let (sesion, numero) = resto.rsplit_once("#m")?;
    Some((herramienta, sesion, numero.parse().ok()?))
}

/// Lo que consultan los cambios de un objetivo para derivar sus metadatos: las copias de las
/// conversaciones citadas y el historial de cada ubicación git. Cada copia y cada historial se
/// leen como mucho una vez.
struct Material<'a> {
    proyecto: &'a ProyectoConfig,
    /// `<biblioteca>/<slug>/conversaciones`.
    conversaciones: PathBuf,
    /// El encabezado de cada copia `(herramienta, sesión)`, o `None` si no se pudo leer.
    copias: HashMap<(String, String), Option<EncabezadoCopia>>,
    /// El historial de cada ubicación git, por su posición en `proyecto.ubicaciones`.
    historiales: HashMap<usize, Vec<CommitLog>>,
}

impl<'a> Material<'a> {
    fn nuevo(biblioteca: &Path, proyecto: &'a ProyectoConfig) -> Self {
        Material {
            proyecto,
            conversaciones: biblioteca.join(&proyecto.slug).join("conversaciones"),
            copias: HashMap::new(),
            historiales: HashMap::new(),
        }
    }

    /// El cambio número `indice` del objetivo, con los metadatos que se derivan de sus citas,
    /// y su cuerpo.
    fn derivar(
        &mut self,
        validado: CambioValidado,
        indice: usize,
        objetivo: &str,
    ) -> (Cambio, String) {
        let citado = Citado::de(&validado.citas);
        // La copia de cada sesión citada (`None` si no se pudo leer), con sus mensajes citados.
        let copias: Vec<(Option<EncabezadoCopia>, &BTreeSet<usize>)> = citado
            .sesiones
            .iter()
            .map(|((herramienta, sesion), mensajes)| (self.copia(herramienta, sesion), mensajes))
            .collect();
        // La ubicación git de cada commit citado y los archivos que toca, si alguna lo tiene.
        let ubicados: Vec<Option<(&UbicacionConfig, Vec<String>)>> =
            citado.commits.iter().map(|hash| self.commit(hash)).collect();

        let leidas = || copias.iter().map(|(copia, _)| copia.as_ref());
        let agente = match citado.herramienta() {
            Some(herramienta) => Agente {
                herramienta: herramienta.to_owned(),
                modelo: comun(leidas().map(|copia| copia.and_then(|copia| copia.modelo.as_deref()))),
            },
            None => Agente {
                herramienta: HERRAMIENTA_DESCONOCIDA.to_owned(),
                modelo: None,
            },
        };
        let carpeta_git = ubicados.iter().flatten().next().map(|(ubicacion, _)| ubicacion.ruta.clone());
        let carpeta = comun(leidas().map(|copia| copia.map(|copia| copia.cwd.as_str())))
            .or(carpeta_git)
            .unwrap_or_else(|| CARPETA_DESCONOCIDA.to_owned());
        let commit = citado.commits.first().cloned();
        let integracion = match (&commit, ubicados.first()) {
            (Some(hash), Some(Some((ubicacion, _)))) => integracion(ubicacion, hash),
            _ => EstadoIntegracion::Desconocido,
        };

        // Una ruta que tocan la conversación y un commit queda una sola vez, como edición.
        let mut archivos = BTreeMap::new();
        let mut pruebas = Vec::new();
        for (copia, mensajes) in &copias {
            let Some(copia) = copia else {
                continue;
            };
            // Como en las actas: cada ruta se resuelve contra el cwd y se guarda relativa a la
            // ubicación del proyecto que contiene ese cwd; lo que cae fuera de ella no se guarda.
            let ubicacion = ubicacion_de(slice::from_ref(self.proyecto), &copia.cwd)
                .map(|(_, ubicacion)| ubicacion);
            for edicion in &copia.ediciones {
                if !mensajes.contains(&edicion.n_mensaje) {
                    continue;
                }
                let Some(ruta) = ubicacion
                    .and_then(|ubicacion| ruta_relativa(&ubicacion.ruta, &copia.cwd, &edicion.ruta))
                else {
                    continue;
                };
                archivos.entry(normalizar(&ruta)).or_insert(ArchivoTocado {
                    ruta,
                    fuente: FuenteArchivo::Conversacion,
                });
            }
            for extracto in &copia.pruebas {
                if !mensajes.contains(&extracto.n_mensaje) {
                    continue;
                }
                pruebas.push(Prueba {
                    que: extracto.comando.clone(),
                    donde: carpeta.clone(),
                    resultado: clasificar_prueba(extracto),
                    evidencia: extracto.extracto.clone(),
                });
            }
        }
        for (_, rutas) in ubicados.iter().flatten() {
            for ruta in rutas {
                archivos.entry(normalizar(ruta)).or_insert_with(|| ArchivoTocado {
                    ruta: ruta.clone(),
                    fuente: FuenteArchivo::Git,
                });
            }
        }
        let estado = if pruebas.is_empty() { "sin_probar" } else { "con_pruebas" };

        let fecha = validado
            .fecha
            .and_hms_opt(12, 0, 0)
            .expect("las 12:00 existen en cualquier fecha")
            .and_utc();
        let cambio = Cambio {
            id: id_reconstruido(validado.fecha, indice, objetivo),
            acta_id: None,
            proyecto: self.proyecto.slug.clone(),
            fecha,
            agente,
            titulo: validado.titulo,
            componentes: validado.componentes,
            ubicacion: Ubicacion {
                carpeta,
                rama: None,
                commit,
                integracion,
            },
            archivos: archivos.into_values().collect(),
            commits: citado.commits,
            verificacion: Verificacion {
                estado: estado.to_owned(),
                pruebas,
            },
            pendiente: validado.pendiente,
            origen: Origen::Reconstruido,
            fuentes: validado.fuentes,
            conversacion_no_identificada: false,
            conversacion_pudo_quedar_incompleta: false,
        };
        (cambio, validado.texto)
    }

    /// El encabezado de la copia de la sesión, o `None` si no se pudo leer.
    fn copia(&mut self, herramienta: &str, sesion: &str) -> Option<EncabezadoCopia> {
        let conversaciones = &self.conversaciones;
        self.copias
            .entry((herramienta.to_owned(), sesion.to_owned()))
            .or_insert_with(|| {
                let ruta = conversaciones.join(herramienta).join(format!("{sesion}.md"));
                leer_copia(&ruta)
                    .inspect_err(|error| {
                        tracing::warn!(
                            ruta = %ruta.display(),
                            "No se pudo leer una copia que cita la línea: {error:#}"
                        );
                    })
                    .ok()
                    .map(|(encabezado, _)| encabezado)
            })
            .clone()
    }

    /// La primera ubicación git del proyecto, en el orden de `proyecto.toml`, cuyo historial
    /// tiene el commit, y los archivos que el commit toca. Un historial que no se puede leer
    /// cuenta como vacío.
    fn commit(&mut self, hash: &str) -> Option<(&'a UbicacionConfig, Vec<String>)> {
        let proyecto = self.proyecto;
        for (posicion, ubicacion) in proyecto.ubicaciones.iter().enumerate() {
            if ubicacion.tipo != "git" {
                continue;
            }
            let historial = self.historiales.entry(posicion).or_insert_with(|| {
                git::log(Path::new(&ubicacion.ruta)).unwrap_or_else(|error| {
                    tracing::warn!(
                        ruta = %ubicacion.ruta,
                        "No se pudo leer el historial; sus commits no aportan a la línea: {error:#}"
                    );
                    Vec::new()
                })
            });
            if let Some(encontrado) = historial.iter().find(|commit| commit.hash == hash) {
                return Some((ubicacion, encontrado.archivos.clone()));
            }
        }
        None
    }
}

/// Si el commit está en la rama principal de su ubicación. Sin rama principal, o si git falla,
/// no se sabe.
fn integracion(ubicacion: &UbicacionConfig, commit: &str) -> EstadoIntegracion {
    let Some(rama) = ubicacion.rama_principal.as_deref() else {
        return EstadoIntegracion::Desconocido;
    };
    match git::contiene(Path::new(&ubicacion.ruta), rama, commit) {
        Ok(true) => EstadoIntegracion::IntegradoEnPrincipal,
        Ok(false) => EstadoIntegracion::EnRama,
        Err(error) => {
            tracing::warn!(
                ruta = %ubicacion.ruta,
                "No se pudo comprobar si {commit} está en {rama}: {error:#}"
            );
            EstadoIntegracion::Desconocido
        }
    }
}

/// El valor que comparten todos los de `valores` (igualdad de texto), o `None` si no hay
/// ninguno, si alguno falta o si difieren.
fn comun<'v>(valores: impl IntoIterator<Item = Option<&'v str>>) -> Option<String> {
    let mut valores = valores.into_iter();
    let primero = valores.next()??;
    valores.all(|valor| valor == Some(primero)).then(|| primero.to_owned())
}
