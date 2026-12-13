use std::collections::{HashMap, HashSet};
use std::fs::{self, Metadata};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use regex::RegexSet;
use tokio::time::MissedTickBehavior;

use crate::biblioteca::Biblioteca;
use crate::config::Config;
use crate::conversaciones::{Lector, firma_de_archivo, guardar_copia};
use crate::git;
use crate::indice::{DocIndexado, Indice, TipoDoc};
use crate::proyectos::{
    ProyectoConfig, UbicacionConfig, cargar_proyectos, con_barras, esta_dentro_de, normalizar,
    relativa, ubicacion_de,
};
use crate::reconstruccion::zip;
use crate::secretos::{Exclusiones, Filtro};

const TAMANO_MAXIMO_DOCUMENTO: i64 = 2 * 1024 * 1024;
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
        self.pasada(false)
    }

    /// Como `pasada_conversaciones`, pero con los candidatos históricos de cada lector: todas
    /// las conversaciones de las ubicaciones, no solo las recientes. Lo usa `alejandria importar`.
    /// Un archivo que no cambió desde la última lectura no se copia otra vez.
    pub fn pasada_historica(&self) -> Result<usize> {
        self.pasada(true)
    }

    fn pasada(&self, historica: bool) -> Result<usize> {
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
            let candidatos = if historica {
                lector.candidatos_historicos(&ubicaciones)
            } else {
                lector.candidatos(&ubicaciones)
            };
            let candidatos = match candidatos {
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
        let (mtime, tamano) = match lector.firma(archivo) {
            Ok(Some(firma)) => firma,
            Ok(None) => return Ok(false),
            Err(error) => {
                tracing::warn!(ruta = %archivo.display(), "No se pudo consultar la conversación: {error:#}");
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
            // No marcamos la lectura: si el usuario registra este proyecto más adelante, las
            // conversaciones previas deben seguir disponibles en la próxima pasada o importación.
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

    /// Indexa los documentos de los proyectos: los `*.md` y `README.txt` de sus ubicaciones,
    /// los `.md` y `.txt` de los zips de `reconstruccion.zips` y los `documentos_extra`. Como
    /// en las conversaciones, un error en un archivo, una carpeta o un proyecto se anota y se
    /// salta; solo los del índice devuelven `Err`.
    pub fn pasada_documentos(&self) -> Result<usize> {
        let proyectos = cargar_proyectos(self.biblioteca.raiz())?;
        let mut indexados = 0;

        for proyecto in &proyectos {
            let exclusiones_proyecto = match compilar_globs(&proyecto.exclusiones) {
                Ok(exclusiones) => exclusiones,
                Err(error) => {
                    // Sin sus exclusiones no se puede indexar con seguridad: se salta el proyecto.
                    tracing::warn!(proyecto = %proyecto.slug, "Se omitió el proyecto por sus exclusiones: {error:#}");
                    continue;
                }
            };
            let zips = match compilar_globs(&proyecto.reconstruccion.zips) {
                Ok(zips) => zips,
                Err(error) => {
                    tracing::warn!(proyecto = %proyecto.slug, "Se omitieron los zips del proyecto por sus patrones: {error:#}");
                    GlobSet::empty()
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
                if zips.is_empty() {
                    continue;
                }
                for archivo in self.zips_de(&proyectos, proyecto, ubicacion, &exclusiones_proyecto, &zips) {
                    if vistos.insert(id_documento(&archivo)) {
                        indexados +=
                            self.indexar_zip(proyecto, ubicacion, &exclusiones_proyecto, &archivo)?;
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
            self.fuera_de(proyectos, proyecto, ubicacion, exclusiones_proyecto, ruta, directorio)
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
        recorrer(&raiz, &mut excluida, es_documento)
    }

    /// Los zips de una ubicación que cumplen `zips` (relativos a ella). Se buscan en la
    /// carpeta, no con git: un zip de traspaso suele estar en `.gitignore` y el usuario lo
    /// pidió de forma explícita. Solo se recorre desde la carpeta fija de cada patrón.
    fn zips_de(
        &self,
        proyectos: &[ProyectoConfig],
        proyecto: &ProyectoConfig,
        ubicacion: &UbicacionConfig,
        exclusiones_proyecto: &GlobSet,
        zips: &GlobSet,
    ) -> Vec<PathBuf> {
        let raiz = PathBuf::from(&ubicacion.ruta);
        let mut excluida = |ruta: &Path, directorio: bool| {
            self.fuera_de(proyectos, proyecto, ubicacion, exclusiones_proyecto, ruta, directorio)
        };
        let es_zip =
            |ruta: &Path| zips.is_match(normalizar(&relativa(ubicacion, &ruta.to_string_lossy())));
        let mut encontrados = Vec::new();
        for patron in &proyecto.reconstruccion.zips {
            encontrados.extend(recorrer(&raiz.join(carpeta_fija(patron)), &mut excluida, es_zip));
        }
        encontrados.sort();
        encontrados.dedup();
        encontrados
    }

    /// `true` si `ruta` no se recorre desde `ubicacion`: es de otra ubicación (una más
    /// específica, de este u otro proyecto) o la excluyen las exclusiones.
    fn fuera_de(
        &self,
        proyectos: &[ProyectoConfig],
        proyecto: &ProyectoConfig,
        ubicacion: &UbicacionConfig,
        exclusiones_proyecto: &GlobSet,
        ruta: &Path,
        directorio: bool,
    ) -> bool {
        let es_de_otra = !ubicacion_de(proyectos, &ruta.to_string_lossy())
            .is_some_and(|(dueno, propia)| std::ptr::eq(dueno, proyecto) && std::ptr::eq(propia, ubicacion));
        es_de_otra || self.excluida(exclusiones_proyecto, Some(ubicacion), ruta, directorio)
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
        let (mtime, tamano) = match firma_de_archivo(archivo) {
            Ok(Some(firma)) => firma,
            Ok(None) => return Ok(false),
            Err(error) => {
                tracing::warn!(ruta = %archivo.display(), "No se pudo consultar el documento: {error:#}");
                return Ok(false);
            }
        };
        let id = id_documento(archivo);
        // Primero la marca de lectura: un archivo que no cambió no se vuelve a abrir ni a avisar.
        if self.indice.lectura(LECTOR_DOCUMENTOS, &id)? == Some((mtime, tamano)) {
            return Ok(false);
        }
        if tamano > TAMANO_MAXIMO_DOCUMENTO {
            tracing::warn!(ruta = %archivo.display(), tamano, "Se omitió un documento de más de 2 MB");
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
        let fecha = DateTime::<Utc>::from_timestamp_nanos(mtime);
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

    /// Indexa los `.md` y `.txt` de un zip como documentos del proyecto, con id
    /// `doc:<zip>!<miembro>`. Nada se extrae a disco. Devuelve cuántos miembros indexó; los
    /// errores del zip o de un miembro se anotan y se saltan, solo los del índice se propagan.
    ///
    /// Las exclusiones de un miembro se prueban sobre `<carpeta del zip>/<miembro>` y sobre
    /// cada carpeta del zip que lo contiene, con la misma poda que en disco: `**/private`
    /// excluye `private/notas.md` aunque el patrón solo nombre la carpeta. La firma del zip
    /// evita releerlo mientras no cambie.
    fn indexar_zip(
        &self,
        proyecto: &ProyectoConfig,
        ubicacion: &UbicacionConfig,
        exclusiones_proyecto: &GlobSet,
        archivo: &Path,
    ) -> Result<usize> {
        if self.excluida(exclusiones_proyecto, Some(ubicacion), archivo, false) {
            return Ok(0);
        }
        let (mtime, tamano) = match firma_de_archivo(archivo) {
            Ok(Some(firma)) => firma,
            Ok(None) => return Ok(0),
            Err(error) => {
                tracing::warn!(ruta = %archivo.display(), "No se pudo consultar el zip: {error:#}");
                return Ok(0);
            }
        };
        let id_zip = id_documento(archivo);
        if self.indice.lectura(LECTOR_DOCUMENTOS, &id_zip)? == Some((mtime, tamano)) {
            return Ok(0);
        }
        let miembros = match zip::listar_miembros(archivo) {
            Ok(miembros) => miembros,
            Err(error) => {
                tracing::warn!(ruta = %archivo.display(), "No se pudo listar el zip: {error:#}");
                return Ok(0);
            }
        };
        let carpeta = archivo.parent().unwrap_or(archivo);
        let ruta_zip = relativa(ubicacion, &con_barras(&archivo.to_string_lossy()));
        let fecha = DateTime::<Utc>::from_timestamp_nanos(mtime).to_rfc3339();
        let mut excluida =
            |ruta: &Path, directorio: bool| self.excluida(exclusiones_proyecto, Some(ubicacion), ruta, directorio);
        let mut carpetas = HashMap::new();
        let mut indexados = 0;
        for miembro in miembros {
            if !miembro_admitido(&miembro) {
                continue;
            }
            let ruta = carpeta.join(&miembro);
            if ruta
                .parent()
                .is_some_and(|padre| carpeta_excluida(padre, carpeta, &mut carpetas, &mut excluida))
                || excluida(&ruta, false)
            {
                continue;
            }
            let texto = match zip::leer_miembro(archivo, &miembro, TAMANO_MAXIMO_DOCUMENTO as u64) {
                Ok(Some(texto)) => texto,
                Ok(None) => {
                    tracing::warn!(ruta = %archivo.display(), miembro, "Se omitió un miembro de zip de más de 2 MB");
                    continue;
                }
                Err(error) => {
                    tracing::warn!(ruta = %archivo.display(), miembro, "No se pudo leer un miembro del zip: {error:#}");
                    continue;
                }
            };
            let titulo = miembro.rsplit('/').next().unwrap_or(&miembro).to_owned();
            self.indice.indexar(&DocIndexado {
                id: format!("{id_zip}!{miembro}"),
                proyecto: proyecto.slug.clone(),
                tipo: TipoDoc::DocProyecto,
                titulo,
                cuerpo: self.filtro.filtrar(&texto).texto,
                ruta: format!("{ruta_zip}!{miembro}"),
                fecha: fecha.clone(),
                agente: None,
            })?;
            indexados += 1;
        }
        self.indice.guardar_lectura(LECTOR_DOCUMENTOS, &id_zip, mtime, tamano)?;
        Ok(indexados)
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
        let (_tx, rx) = tokio::sync::watch::channel(false);
        self.correr_hasta(rx).await;
    }

    pub async fn correr_hasta(self: Arc<Self>, detener: tokio::sync::watch::Receiver<bool>) {
        if *detener.borrow() {
            return;
        }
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
        let mut detener_conv = detener.clone();
        let bucle_conversaciones = tokio::spawn(async move {
            let mut intervalo = tokio::time::interval(Duration::from_secs(intervalo_conversaciones));
            // Con `Delay`, una pasada larga retrasa la siguiente en vez de dispararlas seguidas.
            intervalo.set_missed_tick_behavior(MissedTickBehavior::Delay);
            intervalo.tick().await;
            loop {
                tokio::select! {
                    _ = detener_conv.changed() => {
                        if *detener_conv.borrow() {
                            break;
                        }
                    }
                    _ = intervalo.tick() => {
                        let pasada = Arc::clone(&conversaciones);
                        let resultado = tokio::task::spawn_blocking(move || pasada.pasada_conversaciones()).await;
                        registrar_resultado("conversaciones", resultado);
                    }
                }
            }
        });

        let documentos = Arc::clone(&self);
        let intervalo_documentos = self.config.vigilante.intervalo_documentos_min.max(1);
        let mut detener_docs = detener;
        let bucle_documentos = tokio::spawn(async move {
            let mut intervalo = tokio::time::interval(Duration::from_secs(intervalo_documentos.saturating_mul(60)));
            intervalo.set_missed_tick_behavior(MissedTickBehavior::Delay);
            intervalo.tick().await;
            loop {
                tokio::select! {
                    _ = detener_docs.changed() => {
                        if *detener_docs.borrow() {
                            break;
                        }
                    }
                    _ = intervalo.tick() => {
                        let pasada = Arc::clone(&documentos);
                        let resultado = tokio::task::spawn_blocking(move || pasada.pasada_documentos()).await;
                        registrar_resultado("documentos", resultado);
                    }
                }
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

/// Compila los globs de un proyecto (exclusiones, zips, patrones de la reconstrucción) para
/// probarlos sobre rutas pasadas por `normalizar`.
pub(crate) fn compilar_globs(patrones: &[String]) -> Result<GlobSet> {
    let mut compilador = GlobSetBuilder::new();
    for patron in patrones {
        compilador.add(
            GlobBuilder::new(&normalizar(patron))
                .literal_separator(true)
                .case_insensitive(true)
                .build()
                .with_context(|| format!("patrón inválido: {patron}"))?,
        );
    }
    compilador.build().context("compilar los patrones del proyecto")
}

/// La carpeta fija con que empieza un patrón relativo: `handoffs` en `handoffs/**/*.zip`,
/// vacía en `**/*.zip`. Basta con recorrer desde ahí para encontrar lo que cumple el patrón.
fn carpeta_fija(patron: &str) -> PathBuf {
    let partes: Vec<&str> = patron.split(['/', '\\']).filter(|parte| !parte.is_empty()).collect();
    partes[..partes.len().saturating_sub(1)]
        .iter()
        .copied()
        .take_while(|parte| *parte != ".." && !parte.contains(['*', '?', '[', ']', '{', '}']))
        .collect()
}

/// Un miembro de zip entra si es `.md` o `.txt` (sin importar mayúsculas) y su nombre es una
/// ruta relativa simple: sin `..`, no absoluta y sin `*`, `?`, `[`, `]` (que `tar.exe` toma
/// como comodines al pedir el miembro) ni `\`.
fn miembro_admitido(miembro: &str) -> bool {
    let de_texto = Path::new(miembro)
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("md") || extension.eq_ignore_ascii_case("txt"));
    let absoluta = miembro.starts_with('/') || miembro.as_bytes().get(1) == Some(&b':');
    de_texto && !absoluta && !miembro.contains("..") && !miembro.contains(['*', '?', '[', ']', '\\'])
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

/// Recorre `raiz` y devuelve los archivos que `admitido` acepta (los documentos o los zips).
/// Las carpetas excluidas se saltan sin entrar en ellas, los enlaces simbólicos no se siguen
/// y un error en una carpeta o entrada se anota y se sigue con el resto.
fn recorrer(
    raiz: &Path,
    mut excluida: impl FnMut(&Path, bool) -> bool,
    admitido: impl Fn(&Path) -> bool,
) -> Vec<PathBuf> {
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
            } else if tipo.is_file() && admitido(&ruta) && !excluida(&ruta, false) {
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

#[cfg(test)]
mod pruebas_zip {
    use super::*;

    #[test]
    fn miembro_admitido_solo_md_y_txt_con_ruta_simple() {
        for admitido in ["notas.md", "sub/LEEME.TXT", "Plan.Md", "decisión.md"] {
            assert!(miembro_admitido(admitido), "{admitido}");
        }
        for rechazado in [
            "datos.bin",
            ".env",
            "sub/",
            "../fuera.md",
            "sub/../fuera.md",
            "/absoluta.md",
            "C:/absoluta.md",
            "comodin*.md",
            "pregunta?.md",
            "corchete[1].md",
            r"sub\barra.md",
        ] {
            assert!(!miembro_admitido(rechazado), "{rechazado}");
        }
    }

    #[test]
    fn carpeta_fija_es_lo_que_precede_al_primer_comodin() {
        assert_eq!(carpeta_fija("handoffs/**/*.zip"), PathBuf::from("handoffs"));
        assert_eq!(carpeta_fija("docs/traspasos/*.zip"), PathBuf::from("docs/traspasos"));
        assert_eq!(carpeta_fija("handoffs/demo.zip"), PathBuf::from("handoffs"));
        assert_eq!(carpeta_fija("**/*.zip"), PathBuf::new());
        assert_eq!(carpeta_fija("demo.zip"), PathBuf::new());
        assert_eq!(carpeta_fija("../otros/*.zip"), PathBuf::new());
    }
}
