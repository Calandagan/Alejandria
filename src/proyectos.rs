use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

// Un solo tipo de estado en todo el crate: el del modelo (`Ubicacion.integracion`).
pub use crate::modelo::EstadoIntegracion;

#[derive(Clone, Debug, Deserialize)]
pub struct ProyectoConfig {
    pub nombre: String,
    pub slug: String,
    #[serde(default)]
    pub ubicaciones: Vec<UbicacionConfig>,
    #[serde(default)]
    pub documentos_extra: Vec<String>,
    #[serde(default)]
    pub documentos_ficha: Vec<String>,
    #[serde(default)]
    pub exclusiones: Vec<String>,
    #[serde(default)]
    pub componentes: Vec<String>,
    #[serde(default)]
    pub reconstruccion: ConfigReconstruccion,
}

/// Tabla `[reconstruccion]` de `proyecto.toml`. Los patrones son globs relativos a cada
/// ubicación; `excluir_sesiones` lista ids de sesión.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct ConfigReconstruccion {
    /// Documentos de investigación: entran con un recorte más corto.
    #[serde(default)]
    pub investigacion: Vec<String>,
    /// Documentos que no entran en la reconstrucción.
    #[serde(default)]
    pub excluir: Vec<String>,
    #[serde(default)]
    pub excluir_sesiones: Vec<String>,
    /// Zips cuyos `.md` y `.txt` indexa el vigilante.
    #[serde(default)]
    pub zips: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct UbicacionConfig {
    pub ruta: String,
    pub tipo: String,
    #[serde(default)]
    pub rama_principal: Option<String>,
}

/// Lee los `proyecto.toml` de la biblioteca. Un proyecto mal escrito (TOML inválido o carpeta
/// distinta de su slug) se anota con `warn!` y se salta: no debe impedir que los demás
/// proyectos se vigilen.
pub fn cargar_proyectos(biblioteca_raiz: &Path) -> Result<Vec<ProyectoConfig>> {
    let mut proyectos = Vec::new();
    let entradas = match fs::read_dir(biblioteca_raiz) {
        Ok(entradas) => entradas,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(proyectos),
        Err(error) => return Err(error).with_context(|| format!("listar proyectos en {}", biblioteca_raiz.display())),
    };
    for entrada in entradas {
        let entrada = match entrada {
            Ok(entrada) => entrada,
            Err(error) => {
                tracing::warn!("No se pudo leer una entrada de {}: {error:#}", biblioteca_raiz.display());
                continue;
            }
        };
        let tipo = match entrada.file_type() {
            Ok(tipo) => tipo,
            Err(error) => {
                tracing::warn!("No se pudo consultar {}: {error:#}", entrada.path().display());
                continue;
            }
        };
        if !tipo.is_dir() || tipo.is_symlink() {
            continue;
        }
        let ruta = entrada.path().join("proyecto.toml");
        if !ruta.is_file() {
            continue;
        }
        match cargar_proyecto(&ruta, &entrada.file_name()) {
            Ok(proyecto) => proyectos.push(proyecto),
            Err(error) => {
                tracing::warn!("Se omitió un proyecto con configuración inválida: {error:#}");
            }
        }
    }
    proyectos.sort_by(|a: &ProyectoConfig, b| a.slug.cmp(&b.slug));
    Ok(proyectos)
}

fn cargar_proyecto(ruta: &Path, carpeta: &OsStr) -> Result<ProyectoConfig> {
    let texto = fs::read_to_string(ruta)
        .with_context(|| format!("leer configuración de proyecto {}", ruta.display()))?;
    let proyecto: ProyectoConfig = toml::from_str(&texto)
        .with_context(|| format!("interpretar configuración de proyecto {}", ruta.display()))?;
    ensure!(
        carpeta == OsStr::new(&proyecto.slug),
        "el slug del proyecto no coincide con su carpeta: {}",
        ruta.display()
    );
    Ok(proyecto)
}

/// Barras `/`, minúsculas y sin barra final. Sirve para ids y comparaciones, no para mostrar.
pub fn normalizar(ruta: &str) -> String {
    ruta.replace('\\', "/")
        .to_lowercase()
        .trim_end_matches('/')
        .to_owned()
}

pub fn ubicacion_de<'a>(
    proyectos: &'a [ProyectoConfig],
    ruta: &str,
) -> Option<(&'a ProyectoConfig, &'a UbicacionConfig)> {
    let ruta = componentes(ruta);
    proyectos
        .iter()
        .flat_map(|proyecto| {
            proyecto
                .ubicaciones
                .iter()
                .map(move |ubicacion| (proyecto, ubicacion))
        })
        .filter(|(_, ubicacion)| es_prefijo(&componentes(&ubicacion.ruta), &ruta))
        // Gana la ubicación más profunda: tiene más componentes en común con la ruta.
        .max_by_key(|(_, ubicacion)| componentes(&ubicacion.ruta).len())
}

/// `true` si `ruta` es la `ubicacion` o está dentro de ella. Compara por componentes, igual que
/// `ubicacion_de`: sin distinguir mayúsculas ni barras, y `demo2` no está dentro de `demo`.
pub fn ruta_dentro_de(ruta: &str, ubicacion: &str) -> bool {
    esta_dentro_de(ubicacion, ruta)
}

/// Ruta de `ruta` respecto a la ubicación, con `/` y con sus mayúsculas originales. Si `ruta`
/// no cae dentro de la ubicación, devuelve la ruta entera con `/`.
pub fn relativa(ubicacion: &UbicacionConfig, ruta: &str) -> String {
    let raiz = componentes(&ubicacion.ruta);
    let partes = componentes(ruta);
    if es_prefijo(&raiz, &partes) {
        partes[raiz.len()..].join("/")
    } else {
        con_barras(ruta)
    }
}

/// La ruta con `/` y sin barra final, conservando mayúsculas (para mostrar o guardar).
pub(crate) fn con_barras(ruta: &str) -> String {
    ruta.replace('\\', "/").trim_end_matches('/').to_owned()
}

/// `true` si `ruta` es `carpeta` o está dentro de ella (sin distinguir mayúsculas ni barras).
pub(crate) fn esta_dentro_de(carpeta: &str, ruta: &str) -> bool {
    es_prefijo(&componentes(carpeta), &componentes(ruta))
}

pub fn estado_integracion(
    ubicacion: &UbicacionConfig,
    git: Option<&crate::git::EstadoGit>,
    archivos_del_cambio: &[String],
) -> EstadoIntegracion {
    let Some(git) = git else {
        return EstadoIntegracion::Desconocido;
    };
    if archivos_del_cambio
        .iter()
        .any(|archivo| esta_sucio(&git.sucios, archivo))
    {
        return EstadoIntegracion::SoloEnCopiaDeTrabajo;
    }
    if archivos_del_cambio.is_empty() && !git.sucios.is_empty() {
        return EstadoIntegracion::Desconocido;
    }
    if git.en_remoto {
        return EstadoIntegracion::Publicado;
    }
    if ubicacion.rama_principal.as_deref() == Some(git.rama.as_str()) {
        EstadoIntegracion::IntegradoEnPrincipal
    } else {
        EstadoIntegracion::EnRama
    }
}

/// Calcula la integración solo si Git reconoce al menos una ruta declarada.
pub fn estado_integracion_comprobada(
    ubicacion: &UbicacionConfig,
    git: Option<&crate::git::EstadoGit>,
    declarados: &[String],
    archivos_repositorio: &[String],
) -> EstadoIntegracion {
    let comparables: Vec<_> = declarados
        .iter()
        .filter(|declarado| {
            archivos_repositorio
                .iter()
                .any(|archivo| normalizar(archivo) == normalizar(declarado))
        })
        .cloned()
        .collect();
    if comparables.is_empty() {
        return EstadoIntegracion::Desconocido;
    }
    estado_integracion(ubicacion, git, &comparables)
}

/// Un archivo está sucio si aparece en `sucios` o si una carpeta de `sucios` (termina en `/`,
/// como las carpetas sin seguimiento) lo contiene.
pub(crate) fn esta_sucio(sucios: &[String], archivo: &str) -> bool {
    let partes = componentes(archivo);
    sucios.iter().any(|sucio| {
        let del_sucio = componentes(sucio);
        if sucio.ends_with(['/', '\\']) {
            es_prefijo(&del_sucio, &partes)
        } else {
            es_igual(&del_sucio, &partes)
        }
    })
}

/// Partes de una ruta separadas por `/` o `\`, quitando prefijos largos de Windows (`\\?\`) y
/// resolviendo `.` y `..` léxicamente para que `proyecto/../otro` no pase como prefijo de
/// `proyecto`. Conserva la raíz (`/` o `//`) para distinguir rutas absolutas de relativas en POSIX.
fn componentes(ruta: &str) -> Vec<&str> {
    let mut partes = Vec::new();
    let mut es_absoluta = false;
    let resto = if let Some(r) = ruta
        .strip_prefix(r"\\?\")
        .or_else(|| ruta.strip_prefix(r"\?\"))
        .or_else(|| ruta.strip_prefix("//?/"))
        .or_else(|| ruta.strip_prefix("/?/"))
    {
        if let Some(unc) = r.get(..4).filter(|p| p.eq_ignore_ascii_case("unc\\") || p.eq_ignore_ascii_case("unc/")).map(|_| &r[4..]) {
            partes.push("//");
            es_absoluta = true;
            unc
        } else {
            r
        }
    } else if let Some(unc) = ruta.strip_prefix(r"\\").or_else(|| ruta.strip_prefix("//")) {
        partes.push("//");
        es_absoluta = true;
        unc
    } else if let Some(abs) = ruta.strip_prefix('/').or_else(|| ruta.strip_prefix('\\')) {
        partes.push("/");
        es_absoluta = true;
        abs
    } else {
        ruta
    };

    for parte in resto.split(['/', '\\']) {
        match parte {
            "" | "." => {}
            ".." => {
                let es_raiz = partes.len() == 1
                    && (es_absoluta || es_unidad_windows(partes[0]));
                let puede_subir = !partes.is_empty() && !es_raiz && partes.last() != Some(&"..");
                if puede_subir {
                    partes.pop();
                } else if !es_absoluta && !(partes.len() == 1 && es_unidad_windows(partes[0])) {
                    partes.push("..");
                }
            }
            otra => partes.push(otra),
        }
    }
    partes
}

fn es_unidad_windows(segmento: &str) -> bool {
    let bytes = segmento.as_bytes();
    bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn es_igual(a: &[&str], b: &[&str]) -> bool {
    a.len() == b.len() && es_prefijo(a, b)
}

/// `prefijo` abre `ruta`, parte a parte y sin distinguir mayúsculas. Un prefijo vacío solo
/// coincide con una ruta vacía (una ubicación sin ruta no debe adueñarse de todo).
fn es_prefijo(prefijo: &[&str], ruta: &[&str]) -> bool {
    if prefijo.is_empty() {
        return ruta.is_empty();
    }
    ruta.len() >= prefijo.len()
        && prefijo
            .iter()
            .zip(ruta)
            .all(|(a, b)| a == b || a.to_lowercase() == b.to_lowercase())
}
