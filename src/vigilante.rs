use std::collections::{HashMap, HashSet};
use std::fs::{self, Metadata};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};
use chrono::{DateTime, Utc};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use regex::RegexSet;
use tokio::time::MissedTickBehavior;

use crate::biblioteca::Biblioteca;
use crate::config::Config;
use crate::conversaciones::{Lector, guardar_copia};
use crate::git;
use crate::indice::{DocIndexado, Indice, TipoDoc};
use crate::proyectos::{
    ProyectoConfig, UbicacionConfig, cargar_proyectos, con_barras, esta_dentro_de, normalizar,
    relativa, ubicacion_de,
};
use crate::secretos::{Exclusiones, Filtro};

const TAMANO_MAXIMO_DOCUMENTO: u64 = 2 * 1024 * 1024;
pub(crate) const LECTOR_DOCUMENTOS: &str = "documentos";

pub struct Vigilante {
    pub biblioteca: Biblioteca,
    pub indice: Indice,
    pub filtro: Arc<Filtro>,
    pub exclusiones: Exclusiones,
    pub lectores: Vec<Box<dyn Lector>>,
    pub config: Config,
    /// Carpeta de datos ya resuelta (`Config::resolver` sobre `config.rutas.datos`, respecto de
    /// la carpeta de `alejandria.toml`). El vigilante nunca indexa ni copia nada que esté
    /// dentro de ella: si Alejandría se registra como proyecto, sus propias actas y copias
    /// de `datos/biblioteca` no deben volver a entrar como documentos del proyecto.
    pub datos: PathBuf,
}

impl Vigilante {
    /// Copia e indexa las conversaciones cuyo `cwd` cae en una ubicación de un proyecto.
    ///
    /// Un archivo con error (ilegible, formato roto, nombre de copia inválido) se anota y se
    /// salta: no debe impedir que se procesen los que le siguen ni el otro lector. Solo los
    /// errores que impiden trabajar (el índice, los patrones de prueba) devuelven `Err`.
    pub fn pasada_conversaciones(&self) -> Result<usize> {
        let proyectos = cargar_proyectos(self.biblioteca.raiz())?;
        let ubicaciones: Vec<String> = proyectos
            .iter()
            .flat_map(|proyecto| proyecto.ubicaciones.iter().map(|ubicacion| ubicacion.ruta.clone()))
            .collect();
        let pruebas = RegexSet::new(
            self.config
                .exclusiones
                .patrones_pruebas
                .iter()
                .map(String::as_str),
        )
        .context("compilar los patrones de comandos de prueba")?;
        let mut copiadas = 0;

        for lector in &self.lectores {
            let candidatos = match lector.candidatos(&ubicaciones) {
                Ok(candidatos) => candidatos,
                Err(error) => {
                    tracing::warn!(
                        lector = lector.herramienta(),
                        "No se pudieron listar las conversaciones: {error:#}"
                    );
                    continue;
                }
            };
            for archivo in candidatos {
                if self.exclusiones.excluida(&archivo) || self.es_de_datos(&archivo) {
                    continue;
                }
                copiadas +=
                    self.copiar_conversacion(&**lector, &proyectos, &pruebas, &archivo)? as usize;
            }
        }
        Ok(copiadas)
    }

    /// `Ok(true)` si copió la conversación. Los errores del archivo se anotan y devuelven
    /// `Ok(false)`; solo los del índice se propagan.
    fn copiar_conversacion(
        &self,
        lector: &dyn Lector,
        proyectos: &[ProyectoConfig],
        pruebas: &RegexSet,
        archivo: &Path,
    ) -> Result<bool> {
        let metadata = match metadatos_archivo(archivo) {
            Ok(Some(metadata)) => metadata,
            Ok(None) => return Ok(false),
            Err(error) => {
                tracing::warn!(ruta = %archivo.display(), "No se pudo consultar la conversación: {error:#}");
                return Ok(false);
            }
        };
        let (mtime, tamano) = match firma(&metadata) {
            Ok(firma) => firma,
            Err(error) => {
                tracing::warn!(ruta = %archivo.display(), "No se pudo leer la fecha de la conversación: {error:#}");
                return Ok(false);
            }
        };
        let herramienta = lector.herramienta();
        let clave = archivo.to_string_lossy().into_owned();
        if self.indice.lectura(herramienta, &clave)? == Some((mtime, tamano)) {
            return Ok(false);
        }
        // Desde aquí el archivo queda marcado pase lo que pase: si falla, no se reintenta en
        // cada pasada (siempre fallaría en el mismo lugar) sino cuando el archivo cambie.
        let marcar = || self.indice.guardar_lectura(herramienta, &clave, mtime, tamano);

        let conversacion = match lector.leer(archivo, pruebas) {
            Ok(Some(conversacion)) => conversacion,
            Ok(None) => {
                marcar()?;
                return Ok(false);
            }
            Err(error) => {
                tracing::warn!(ruta = %archivo.display(), "No se pudo leer la conversación: {error:#}");
                marcar()?;
                return Ok(false);
            }
        };
        let Some((proyecto, _)) = ubicacion_de(proyectos, &conversacion.cwd) else {
            marcar()?;
            return Ok(false);
        };
        let destino = self
            .biblioteca
            .raiz()
            .join(&proyecto.slug)
            .join("conversaciones");
        let documento = match guardar_copia(&conversacion, &proyecto.slug, &self.filtro, &destino) {
            Ok((_, documento)) => documento,
            Err(error) => {
                tracing::warn!(ruta = %archivo.display(), "No se pudo guardar la copia de la conversación: {error:#}");
                marcar()?;
                return Ok(false);
            }
        };
        self.indice.indexar(&documento)?;
        marcar()?;
        Ok(true)
    }

    /// Indexa los documentos de los proyectos: los `*.md` y `README.txt` de sus ubicaciones y
    /// los `documentos_extra`. Como en las conversaciones, un error en un archivo, una carpeta
    /// o un proyecto se anota y se salta; solo los del índice devuelven `Err`.
    pub fn pasada_documentos(&self) -> Result<usize> {
        let proyectos = cargar_proyectos(self.biblioteca.raiz())?;
        let mut indexados = 0;

        for proyecto in &proyectos {
            let exclusiones_proyecto = match compilar_exclusiones(&proyecto.exclusiones) {
                Ok(exclusiones) => exclusiones,
                Err(error) => {
                    // Sin sus exclusiones no se puede indexar con seguridad: se salta el proyecto.
                    tracing::warn!(proyecto = %proyecto.slug, "Se omitió el proyecto por sus exclusiones: {error:#}");
                    continue;
                }
            };
            // Un archivo puede salir de una ubicación y de un extra: solo se indexa una vez.
            let mut vistos = HashSet::new();
            for ubicacion in &proyecto.ubicaciones {
                for archivo in self.documentos_de(&proyectos, proyecto, ubicacion, &exclusiones_proyecto) {
                    if vistos.insert(id_documento(&archivo)) {
                        indexados += self.indexar_documento(
                            proyecto,
                            Some(ubicacion),
                            &exclusiones_proyecto,
                            &archivo,
                        )? as usize;
                    }
                }
            }
            indexados += self.indexar_extras(proyecto, &exclusiones_proyecto, &mut vistos)?;
        }
        Ok(indexados)
    }

    /// Los documentos candidatos de una ubicación.
    ///
    /// En una ubicación `git` son los que git no ignora (`.gitignore` incluido), así que no
    /// entran las copias de trabajo de los agentes ni los repos anidados; si git falla, se
    /// recorre la carpeta. En una ubicación `carpeta` se recorre la carpeta.
    ///
    /// Cada archivo es de la ubicación más específica que lo contiene: una carpeta que contiene
    /// otra ubicación no recorre lo que es de esa otra (que la lista con su propio criterio).
    fn documentos_de(
        &self,
        proyectos: &[ProyectoConfig],
        proyecto: &ProyectoConfig,
        ubicacion: &UbicacionConfig,
        exclusiones_proyecto: &GlobSet,
    ) -> Vec<PathBuf> {
        let raiz = PathBuf::from(&ubicacion.ruta);
        let mut excluida = |ruta: &Path, directorio: bool| {
            let es_de_otra = !ubicacion_de(proyectos, &ruta.to_string_lossy())
                .is_some_and(|(dueno, propia)| std::ptr::eq(dueno, proyecto) && std::ptr::eq(propia, ubicacion));
            es_de_otra || self.excluida(exclusiones_proyecto, Some(ubicacion), ruta, directorio)
        };
        if ubicacion.tipo == "git" {
            match git::archivos(&raiz) {
                Ok(listado) => return filtrar_listado(&raiz, &listado, &mut excluida),
                Err(error) => {
                    tracing::warn!(
                        ruta = %raiz.display(),
                        "git falló en la ubicación; se recorre la carpeta: {error:#}"
                    );
                }
            }
        }
        recorrer_documentos(&raiz, &mut excluida)
    }

    /// Indexa los `documentos_extra` del proyecto. Un extra absoluto se indexa aunque caiga
    /// fuera de toda ubicación (por ejemplo, un plan maestro en Descargas); uno relativo se
    /// busca dentro de cada ubicación. Uno que no existe se anota y se sigue.
    fn indexar_extras(
        &self,
        proyecto: &ProyectoConfig,
        exclusiones_proyecto: &GlobSet,
        vistos: &mut HashSet<String>,
    ) -> Result<usize> {
        let mut indexados = 0;
        for extra in &proyecto.documentos_extra {
            let especificado = PathBuf::from(extra);
            let candidatos: Vec<PathBuf> = if especificado.is_absolute() {
                vec![especificado]
            } else {
                proyecto
                    .ubicaciones
                    .iter()
                    .map(|ubicacion| PathBuf::from(&ubicacion.ruta).join(&especificado))
                    .collect()
            };
            let mut existe = false;
            for archivo in candidatos {
                match fs::symlink_metadata(&archivo) {
                    Ok(_) => existe = true,
                    Err(error) if error.kind() == ErrorKind::NotFound => continue,
                    Err(error) => {
                        existe = true;
                        tracing::warn!(ruta = %archivo.display(), "No se pudo consultar el documento extra: {error:#}");
                        continue;
                    }
                }
                if !vistos.insert(id_documento(&archivo)) {
                    continue;
                }
                let ubicacion = ubicacion_de(std::slice::from_ref(proyecto), &archivo.to_string_lossy())
                    .map(|(_, ubicacion)| ubicacion);
                indexados +=
                    self.indexar_documento(proyecto, ubicacion, exclusiones_proyecto, &archivo)? as usize;
            }
            if !existe {
                tracing::warn!(proyecto = %proyecto.slug, "El documento extra no existe: {extra}");
            }
        }
        Ok(indexados)
    }

    /// `Ok(true)` si indexó el documento. Los errores del archivo se anotan y devuelven
    /// `Ok(false)`; solo los del índice se propagan.
    ///
    /// `ubicacion` es la que contiene el archivo; `None` para un extra fuera de toda ubicación.
    /// El id usa la ruta absoluta para que no choquen archivos de igual nombre relativo
    /// (`README.md`) de proyectos o ubicaciones distintos; `ruta` queda relativa a la ubicación.
    fn indexar_documento(
        &self,
        proyecto: &ProyectoConfig,
        ubicacion: Option<&UbicacionConfig>,
        exclusiones_proyecto: &GlobSet,
        archivo: &Path,
    ) -> Result<bool> {
        if self.excluida(exclusiones_proyecto, ubicacion, archivo, false) {
            return Ok(false);
        }
        let metadata = match metadatos_archivo(archivo) {
            Ok(Some(metadata)) => metadata,
            Ok(None) => return Ok(false),
            Err(error) => {
                tracing::warn!(ruta = %archivo.display(), "No se pudo consultar el documento: {error:#}");
                return Ok(false);
            }
        };
        let (mtime, tamano) = match firma(&metadata) {
            Ok(firma) => firma,
            Err(error) => {
                tracing::warn!(ruta = %archivo.display(), "No se pudo leer la fecha del documento: {error:#}");
                return Ok(false);
            }
        };
        let id = id_documento(archivo);
        // Primero la marca de lectura: un archivo que no cambió no se vuelve a abrir ni a avisar.
        if self.indice.lectura(LECTOR_DOCUMENTOS, &id)? == Some((mtime, tamano)) {
            return Ok(false);
        }
        if metadata.len() > TAMANO_MAXIMO_DOCUMENTO {
            tracing::warn!(ruta = %archivo.display(), tamano = metadata.len(), "Se omitió un documento de más de 2 MB");
            self.indice.guardar_lectura(LECTOR_DOCUMENTOS, &id, mtime, tamano)?;
            return Ok(false);
        }
        // Se lee como bytes: un documento que no es UTF-8 (Latin-1, por ejemplo) se indexa con
        // los caracteres inválidos reemplazados, en vez de quedar fuera y avisar en cada pasada.
        let bytes = match fs::read(archivo) {
            Ok(bytes) => bytes,
            Err(error) => {
                tracing::warn!(ruta = %archivo.display(), "No se pudo leer el documento: {error:#}");
                return Ok(false);
            }
        };
        let cuerpo = self.filtro.filtrar(&String::from_utf8_lossy(&bytes)).texto;
        let ruta_absoluta = con_barras(&archivo.to_string_lossy());
        let ruta = match ubicacion {
            Some(ubicacion) => relativa(ubicacion, &ruta_absoluta),
            None => ruta_absoluta.clone(),
        };
        let titulo = archivo
            .file_name()
            .map(|nombre| nombre.to_string_lossy().into_owned())
            .unwrap_or_else(|| ruta.clone());
        let fecha: DateTime<Utc> = metadata
            .modified()
            .map(DateTime::<Utc>::from)
            .unwrap_or_else(|_| Utc::now());
        let documento = DocIndexado {
            id: id.clone(),
            proyecto: proyecto.slug.clone(),
            tipo: TipoDoc::DocProyecto,
            titulo,
            cuerpo,
            ruta,
            fecha: fecha.to_rfc3339(),
            agente: None,
        };
        self.indice.indexar(&documento)?;
        self.indice.guardar_lectura(LECTOR_DOCUMENTOS, &id, mtime, tamano)?;
        Ok(true)
    }

    /// Exclusiones globales, las del proyecto y la carpeta de datos de Alejandría.
    fn excluida(
        &self,
        del_proyecto: &GlobSet,
        ubicacion: Option<&UbicacionConfig>,
        ruta: &Path,
        directorio: bool,
    ) -> bool {
        self.es_de_datos(ruta)
            || excluida(&self.exclusiones, del_proyecto, ubicacion, ruta, directorio)
    }

    fn es_de_datos(&self, ruta: &Path) -> bool {
        esta_dentro_de(&self.datos.to_string_lossy(), &ruta.to_string_lossy())
    }

    pub async fn correr(self: Arc<Self>) {
        let conversacion_inicial = Arc::clone(&self);
        let documentos_inicial = Arc::clone(&self);
        let (conversaciones, documentos) = tokio::join!(
            tokio::task::spawn_blocking(move || conversacion_inicial.pasada_conversaciones()),
            tokio::task::spawn_blocking(move || documentos_inicial.pasada_documentos()),
        );
        registrar_resultado("conversaciones", conversaciones);
        registrar_resultado("documentos", documentos);

        let conversaciones = Arc::clone(&self);
        let intervalo_conversaciones = self.config.vigilante.intervalo_conversaciones_seg.max(1);
        let bucle_conversaciones = tokio::spawn(async move {
            let mut intervalo = tokio::time::interval(Duration::from_secs(intervalo_conversaciones));
            // Con `Delay`, una pasada larga retrasa la siguiente en vez de dispararlas seguidas.
            intervalo.set_missed_tick_behavior(MissedTickBehavior::Delay);
            intervalo.tick().await;
            loop {
                intervalo.tick().await;
                let pasada = Arc::clone(&conversaciones);
                let resultado = tokio::task::spawn_blocking(move || pasada.pasada_conversaciones()).await;
                registrar_resultado("conversaciones", resultado);
            }
        });

        let documentos = Arc::clone(&self);
        let intervalo_documentos = self.config.vigilante.intervalo_documentos_min.max(1);
        let bucle_documentos = tokio::spawn(async move {
            let mut intervalo = tokio::time::interval(Duration::from_secs(intervalo_documentos.saturating_mul(60)));
            intervalo.set_missed_tick_behavior(MissedTickBehavior::Delay);
            intervalo.tick().await;
            loop {
                intervalo.tick().await;
                let pasada = Arc::clone(&documentos);
                let resultado = tokio::task::spawn_blocking(move || pasada.pasada_documentos()).await;
                registrar_resultado("documentos", resultado);
            }
        });
        let _ = tokio::join!(bucle_conversaciones, bucle_documentos);
    }
}

/// El id de un documento: su ruta absoluta normalizada. Es única en toda la biblioteca, a
/// diferencia de la ruta relativa a la ubicación.
fn id_documento(archivo: &Path) -> String {
    format!("doc:{}", normalizar(&archivo.to_string_lossy()))
}

fn metadatos_archivo(ruta: &Path) -> Result<Option<Metadata>> {
    let metadata = match fs::symlink_metadata(ruta) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("consultar {}", ruta.display())),
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Ok(None);
    }
    Ok(Some(metadata))
}

fn firma(metadata: &Metadata) -> Result<(i64, i64)> {
    let mtime: SystemTime = metadata.modified().context("leer fecha de modificación")?;
    let nanos = mtime
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        .min(i64::MAX as u128) as i64;
    let tamano = i64::try_from(metadata.len()).map_err(|_| anyhow!("tamaño de archivo fuera de rango"))?;
    Ok((nanos, tamano))
}

fn compilar_exclusiones(patrones: &[String]) -> Result<GlobSet> {
    let mut compilador = GlobSetBuilder::new();
    for patron in patrones {
        compilador.add(
            GlobBuilder::new(&normalizar(patron))
                .literal_separator(true)
                .case_insensitive(true)
                .build()
                .with_context(|| format!("patrón de exclusión inválido: {patron}"))?,
        );
    }
    compilador.build().context("compilar exclusiones del proyecto")
}

/// Aplica las exclusiones globales y las del proyecto. Las del proyecto se prueban sobre la
/// ruta absoluta y, si hay `ubicacion`, también sobre la ruta relativa a ella (`runtime/**`).
fn excluida(
    globales: &Exclusiones,
    del_proyecto: &GlobSet,
    ubicacion: Option<&UbicacionConfig>,
    ruta: &Path,
    directorio: bool,
) -> bool {
    let del_proyecto_coincide = |ruta: &Path| {
        let absoluta = ruta.to_string_lossy();
        del_proyecto.is_match(normalizar(&absoluta))
            || ubicacion
                .is_some_and(|ubicacion| del_proyecto.is_match(normalizar(&relativa(ubicacion, &absoluta))))
    };
    if globales.excluida(ruta) || del_proyecto_coincide(ruta) {
        return true;
    }
    if !directorio {
        return false;
    }
    // Patrones como `**/node_modules/**` o `runtime/**` coinciden con lo que hay *dentro* de la
    // carpeta, no con la carpeta misma. Para saltarla sin entrar en ella se prueba un hijo
    // ficticio: `__alejandria__` es un nombre que ningún patrón real menciona, así que el hijo
    // queda excluido solo si el patrón excluye todo lo que cuelga de esa carpeta.
    let hijo_ficticio = ruta.join("__alejandria__");
    globales.excluida(&hijo_ficticio) || del_proyecto_coincide(&hijo_ficticio)
}

/// Pasa la lista de `git ls-files` (relativa a `raiz`) a rutas de documentos. Se comprueba cada
/// carpeta que contiene al archivo, con la misma poda que el recorrido, para que las
/// exclusiones de carpeta valgan igual con git que sin él.
fn filtrar_listado(
    raiz: &Path,
    listado: &[String],
    mut excluida: impl FnMut(&Path, bool) -> bool,
) -> Vec<PathBuf> {
    let mut carpetas: HashMap<PathBuf, bool> = HashMap::new();
    let mut documentos = Vec::new();
    for relativa in listado {
        let archivo = raiz.join(relativa);
        let Some(carpeta) = archivo.parent() else {
            continue;
        };
        if es_documento(&archivo)
            && !carpeta_excluida(carpeta, raiz, &mut carpetas, &mut excluida)
            && !excluida(&archivo, false)
        {
            documentos.push(archivo);
        }
    }
    documentos
}

/// Una carpeta está excluida si lo está ella o alguna de las que la contienen hasta `raiz`.
fn carpeta_excluida<F: FnMut(&Path, bool) -> bool>(
    carpeta: &Path,
    raiz: &Path,
    conocidas: &mut HashMap<PathBuf, bool>,
    excluida: &mut F,
) -> bool {
    if let Some(&resultado) = conocidas.get(carpeta) {
        return resultado;
    }
    let resultado = excluida(carpeta, true)
        || (carpeta != raiz
            && carpeta
                .parent()
                .is_some_and(|padre| carpeta_excluida(padre, raiz, conocidas, excluida)));
    conocidas.insert(carpeta.to_path_buf(), resultado);
    resultado
}

/// Recorre `raiz` y devuelve los documentos. Las carpetas excluidas se saltan sin entrar en
/// ellas, los enlaces simbólicos no se siguen y un error en una carpeta o entrada se anota y
/// se sigue con el resto.
fn recorrer_documentos(raiz: &Path, mut excluida: impl FnMut(&Path, bool) -> bool) -> Vec<PathBuf> {
    let mut documentos = Vec::new();
    match metadatos_directorio(raiz) {
        Ok(Some(_)) => {}
        Ok(None) => return documentos,
        Err(error) => {
            tracing::warn!(ruta = %raiz.display(), "No se pudo consultar la ubicación: {error:#}");
            return documentos;
        }
    }
    if excluida(raiz, true) {
        return documentos;
    }
    let mut pendientes = vec![raiz.to_path_buf()];
    while let Some(directorio) = pendientes.pop() {
        let entradas = match fs::read_dir(&directorio) {
            Ok(entradas) => entradas,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => {
                tracing::warn!(ruta = %directorio.display(), "No se pudo listar la carpeta: {error:#}");
                continue;
            }
        };
        for entrada in entradas {
            let entrada = match entrada {
                Ok(entrada) => entrada,
                Err(error) => {
                    tracing::warn!(ruta = %directorio.display(), "No se pudo leer una entrada de la carpeta: {error:#}");
                    continue;
                }
            };
            let tipo = match entrada.file_type() {
                Ok(tipo) => tipo,
                Err(error) => {
                    tracing::warn!(ruta = %entrada.path().display(), "No se pudo consultar la entrada: {error:#}");
                    continue;
                }
            };
            if tipo.is_symlink() {
                continue;
            }
            let ruta = entrada.path();
            if tipo.is_dir() {
                if !excluida(&ruta, true) {
                    pendientes.push(ruta);
                }
            } else if tipo.is_file() && es_documento(&ruta) && !excluida(&ruta, false) {
                documentos.push(ruta);
            }
        }
    }
    documentos.sort();
    documentos
}

fn metadatos_directorio(ruta: &Path) -> Result<Option<Metadata>> {
    let metadata = match fs::symlink_metadata(ruta) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("consultar {}", ruta.display())),
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Ok(None);
    }
    Ok(Some(metadata))
}

fn es_documento(ruta: &Path) -> bool {
    let Some(nombre) = ruta.file_name().and_then(|nombre| nombre.to_str()) else {
        return false;
    };
    nombre.eq_ignore_ascii_case("README.txt")
        || ruta
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
}

fn registrar_resultado(
    pasada: &str,
    resultado: std::result::Result<Result<usize>, tokio::task::JoinError>,
) {
    match resultado {
        Ok(Ok(cantidad)) => tracing::debug!(pasada, cantidad, "Terminó la pasada del vigilante"),
        Ok(Err(error)) => tracing::error!(pasada, "Falló la pasada del vigilante; se reintentará: {error:#}"),
        Err(error) => tracing::error!(pasada, "Falló la tarea de la pasada; se reintentará: {error:#}"),
    }
}
