//! Campos deterministas del cambio: se calculan sin el modelo a partir del acta y de la copia
//! de la conversación.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

use regex::RegexSet;
use serde_json::{Value, json};

use crate::conversaciones::{EncabezadoCopia, ExtractoPrueba, numero_de_ancla};
use crate::modelo::{
    Acta, ArchivoTocado, FuenteArchivo, Prueba, ResultadoPrueba, Verificacion,
};
use crate::proyectos::{UbicacionConfig, esta_dentro_de, normalizar, relativa};
use crate::secretos::recortar;

/// Tope de referencias de mensajes, ediciones y pruebas que se le muestran al modelo: sin él, una
/// conversación larga llevaría el material a un tamaño que ningún modelo barato aguanta.
pub(super) const MAX_REFERENCIAS: usize = 200;
const MAX_EDICIONES: usize = 100;
const MAX_PRUEBAS: usize = 50;

pub(super) struct MaterialConversacion {
    pub(super) encabezado: EncabezadoCopia,
    pub(super) cuerpo: String,
}

/// Referencias que el modelo puede citar.
pub(super) struct Referencias {
    /// Todas las que el notario acepta. La validación usa siempre el conjunto completo.
    pub(super) validas: HashSet<String>,
    /// Las que se le muestran al modelo: las fijas y, de los mensajes, solo las más recientes.
    pub(super) para_el_modelo: Vec<String>,
}

pub(super) fn referencias_validas(acta: &Acta, copia: Option<&MaterialConversacion>) -> Referencias {
    let mut fijas = vec![format!("acta:{}", acta.id)];
    if let Some(commit) = acta.ubicacion.commit.as_deref().filter(|commit| !commit.is_empty()) {
        fijas.push(format!("commit:{commit}"));
    }
    // Por número de mensaje, no por texto: `m10` va después de `m9`.
    let mut mensajes = BTreeMap::<usize, String>::new();
    if let Some(copia) = copia {
        let base = format!("conv:{}:{}", copia.encabezado.herramienta, copia.encabezado.sesion);
        for linea in copia.cuerpo.lines() {
            // Solo el encabezado estricto de la copia crea una referencia: un mensaje que cita
            // una línea `### m99` no debe poder fabricar `conv:…#m99`.
            if let Some(numero) = numero_de_ancla(linea) {
                mensajes.insert(numero, format!("{base}#m{numero}"));
            }
        }
        fijas.push(base);
    }
    let validas = fijas.iter().chain(mensajes.values()).cloned().collect();
    let sitio = MAX_REFERENCIAS.saturating_sub(fijas.len());
    let omitidos = mensajes.len().saturating_sub(sitio);
    let mut para_el_modelo = fijas;
    para_el_modelo.extend(mensajes.into_values().skip(omitidos));
    Referencias { validas, para_el_modelo }
}

pub(super) fn armar_archivos(acta: &Acta, copia: Option<&MaterialConversacion>) -> Vec<ArchivoTocado> {
    let ubicacion = &acta.ubicacion.carpeta;
    let mut archivos = BTreeMap::<String, ArchivoTocado>::new();
    let mut declarados = HashSet::new();
    for ruta in &acta.archivos_declarados {
        if let Some(ruta) = ruta_relativa(ubicacion, ubicacion, ruta) {
            let clave = normalizar(&ruta);
            declarados.insert(clave.clone());
            archivos.insert(
                clave,
                ArchivoTocado {
                    ruta,
                    fuente: FuenteArchivo::Declarado,
                },
            );
        }
    }
    for ruta in &acta.archivos_git {
        if let Some(ruta) = ruta_relativa(ubicacion, ubicacion, ruta) {
            let clave = normalizar(&ruta);
            if declarados.contains(&clave) {
                archivos.insert(
                    clave,
                    ArchivoTocado {
                        ruta,
                        fuente: FuenteArchivo::Git,
                    },
                );
            }
        }
    }
    if let Some(copia) = copia {
        for edicion in &copia.encabezado.ediciones {
            if let Some(ruta) = ruta_relativa(ubicacion, &copia.encabezado.cwd, &edicion.ruta) {
                let clave = normalizar(&ruta);
                archivos.insert(
                    clave,
                    ArchivoTocado {
                        ruta,
                        fuente: FuenteArchivo::Conversacion,
                    },
                );
            }
        }
    }
    archivos.into_values().collect()
}

/// Ediciones de la conversación que caen dentro de la ubicación, de la más antigua a la más
/// reciente, y cuántas quedaron fuera por el tope del material.
pub(super) fn ediciones_material(
    acta: &Acta,
    copia: Option<&MaterialConversacion>,
) -> (Vec<Value>, usize) {
    let Some(copia) = copia else {
        return (Vec::new(), 0);
    };
    let mut ediciones: Vec<(usize, Value)> = copia
        .encabezado
        .ediciones
        .iter()
        .filter_map(|edicion| {
            let ruta = ruta_relativa(
                &acta.ubicacion.carpeta,
                &copia.encabezado.cwd,
                &edicion.ruta,
            )?;
            Some((
                edicion.n_mensaje,
                json!({
                    "ruta": ruta,
                    "n_mensaje": edicion.n_mensaje,
                    "referencia": format!(
                        "conv:{}:{}#m{}",
                        copia.encabezado.herramienta,
                        copia.encabezado.sesion,
                        edicion.n_mensaje
                    ),
                }),
            ))
        })
        .collect();
    // La lista de ediciones no viene ordenada por mensaje; el tope conserva las más recientes.
    ediciones.sort_by_key(|(n_mensaje, _)| *n_mensaje);
    let omitidas = ediciones.len().saturating_sub(MAX_EDICIONES);
    let material = ediciones
        .into_iter()
        .skip(omitidas)
        .map(|(_, edicion)| edicion)
        .collect();
    (material, omitidas)
}

/// Verificación del cambio y el material de pruebas para el modelo. El material lleva como
/// máximo `MAX_PRUEBAS` pruebas (las más recientes); la verificación guardada las conserva todas.
pub(super) fn armar_verificacion(
    acta: &Acta,
    copia: Option<&MaterialConversacion>,
) -> (Verificacion, Vec<Value>) {
    let mut pruebas = Vec::new();
    let mut material = Vec::new();
    if let Some(copia) = copia {
        // TDD puede registrar la misma orden más de una vez (RED y luego GREEN). Para cada
        // comando prevalece la última corrida con evidencia: una corrida posterior sin código de
        // salida ni extracto no debe tapar a una que sí demostró algo.
        let mut elegidas = HashMap::<String, ExtractoPrueba>::new();
        for extracto in &copia.encabezado.pruebas {
            match elegidas.entry(extracto.comando.trim().to_owned()) {
                Entry::Vacant(libre) => {
                    libre.insert(extracto.clone());
                }
                Entry::Occupied(mut ocupada) => {
                    if prevalece(extracto, ocupada.get()) {
                        ocupada.insert(extracto.clone());
                    }
                }
            }
        }
        let mut extractos: Vec<_> = elegidas.into_values().collect();
        // `Conversacion.pruebas` no viene ordenada y el mapa tampoco: el orden de salida es
        // determinista.
        extractos.sort_by(|a, b| (b.n_mensaje, &a.comando).cmp(&(a.n_mensaje, &b.comando)));
        for extracto in extractos {
            let resultado = clasificar_prueba(&extracto);
            let evidencia = format!(
                "conv:{}:{}#m{}",
                copia.encabezado.herramienta, copia.encabezado.sesion, extracto.n_mensaje
            );
            pruebas.push(Prueba {
                que: extracto.comando.clone(),
                donde: donde_prueba(&acta.ubicacion, &copia.encabezado.cwd),
                resultado,
                evidencia,
            });
            material.push(json!({
                "comando": extracto.comando,
                "extracto": extracto.extracto,
                "codigo_salida": extracto.exit_code,
                "mensaje": extracto.n_mensaje,
            }));
        }
    }
    let declarada = !acta.verificacion_declarada.trim().is_empty();
    material.truncate(MAX_PRUEBAS - usize::from(declarada));
    if declarada {
        pruebas.push(Prueba {
            que: acta.verificacion_declarada.clone(),
            donde: donde_prueba(&acta.ubicacion, &acta.carpeta),
            resultado: ResultadoPrueba::NoConcluyente,
            evidencia: format!("acta:{} (declarado, sin evidencia)", acta.id),
        });
        material.push(json!({
            "declaracion": acta.verificacion_declarada,
            "resultado": "no_concluyente",
            "evidencia": format!("acta:{} (declarado, sin evidencia)", acta.id),
        }));
    }
    let estado = if pruebas.is_empty() {
        "sin_probar"
    } else {
        "con_pruebas"
    };
    (Verificacion { estado: estado.into(), pruebas }, material)
}

/// Una corrida demuestra algo si trae código de salida o un extracto que no esté en blanco.
fn tiene_evidencia(extracto: &ExtractoPrueba) -> bool {
    extracto.exit_code.is_some() || !extracto.extracto.trim().is_empty()
}

/// `true` si `nueva` debe reemplazar a `actual` para el mismo comando: gana la corrida con
/// evidencia sobre la que no la tiene y, entre iguales, la de mayor `n_mensaje` (a igualdad, la
/// que viene después en la lista). Si ninguna tiene evidencia queda la última, no concluyente.
fn prevalece(nueva: &ExtractoPrueba, actual: &ExtractoPrueba) -> bool {
    (tiene_evidencia(nueva), nueva.n_mensaje) >= (tiene_evidencia(actual), actual.n_mensaje)
}

/// Señales de fallo en la salida de una prueba. Sin distinguir mayúsculas, salvo `FAILED ` al
/// inicio de línea (pytest y unittest), que va en mayúsculas.
///
/// El espacio entre un número y `failed` es horizontal: `0 failed\n2 passed` no debe leerse como
/// `failed` seguido de un 2 en la línea siguiente.
static SENALES_DE_FALLO: LazyLock<RegexSet> = LazyLock::new(|| {
    RegexSet::new([
        // `3 failed`, `1 error`, `10 errors`: una cantidad distinta de cero delante. `0 errors`
        // no lo es, y `10` no se confunde con `0` gracias al `\b`.
        r"(?i)\b[1-9]\d*[ \t]+(?:failed|errors?)\b",
        // `failed: 3`, `Failed = 2`, `failed 1`.
        r"(?i)failed[ \t]*[:=]?[ \t]*[1-9]",
        // unittest: `FAILED (failures=1, errors=2)`.
        r"(?i)(?:failures|errors)=[1-9]",
        // cargo: `test result: FAILED. 1 passed; 1 failed`.
        r"(?i)test result: failed",
        // unittest / node --test / dotnet test / go test
        r"(?im)^[ \t]*error(?:\[|:)",
        r"(?m)^[ \t]*FAILED ",
        r"(?m)^[ \t]*# fail [1-9]\d*",
        r"(?i)\bFailed!\s*-\s*Failed:\s*[1-9]\d*\b",
        r"(?m)^(?:FAIL\s+\S+|--- FAIL:)",
        r"(?i)Traceback \(most recent call last\)",
    ])
    .expect("expresiones de fallo válidas")
});

/// Señales de que las pruebas pasaron; solo cuentan si no hubo señales de fallo.
static SENALES_DE_PASO: LazyLock<RegexSet> = LazyLock::new(|| {
    RegexSet::new([
        r"(?i)\b[1-9]\d*[ \t]+passed\b",
        r"(?i)\b0 failed\b",
        r"(?i)test result: ok",
        // unittest: una línea `OK` o `OK (skipped=1)`, en mayúsculas.
        r"(?m)^OK(?: |\r?$)",
        // cargo y unittest detallado: `test a ... ok`.
        r"(?im)\.\.\. ok[ \t\r]*$",
        // node --test TAP summary, dotnet test y Pester, go test
        r"(?m)^[ \t]*# pass [1-9]\d*",
        r"(?i)\bPassed!\s*-\s*Failed:\s*0\b",
        r"(?i)\bPassed:\s*[1-9]\d*,\s*Failed:\s*0\b",
        r"(?m)^ok\s+\S+",
    ])
    .expect("expresiones de paso válidas")
});

/// Resultado de una prueba. El código de salida, cuando existe, manda; sin él se lee el texto de
/// salida con `SENALES_DE_FALLO` y `SENALES_DE_PASO`, y lo que no encaja es `NoConcluyente`.
pub fn clasificar_prueba(extracto: &ExtractoPrueba) -> ResultadoPrueba {
    if let Some(codigo) = extracto.exit_code {
        return if codigo == 0 {
            ResultadoPrueba::Paso
        } else {
            ResultadoPrueba::Fallo
        };
    }
    let texto = extracto.extracto.as_str();
    if texto.trim().is_empty() {
        ResultadoPrueba::NoConcluyente
    } else if SENALES_DE_FALLO.is_match(texto) {
        ResultadoPrueba::Fallo
    } else if SENALES_DE_PASO.is_match(texto) {
        ResultadoPrueba::Paso
    } else {
        ResultadoPrueba::NoConcluyente
    }
}

pub(super) fn ultimos_mensajes(cuerpo: &str, maximo: usize) -> String {
    let mut anclas = Vec::new();
    let mut inicio = 0;
    for linea in cuerpo.split_inclusive('\n') {
        if numero_de_ancla(linea).is_some() {
            anclas.push(inicio);
        }
        inicio += linea.len();
    }
    if anclas.is_empty() {
        return String::new();
    }
    let mut elegidos = Vec::new();
    let mut total = 0usize;
    for indice in (0..anclas.len()).rev() {
        let fin = anclas.get(indice + 1).copied().unwrap_or(cuerpo.len());
        let mensaje = &cuerpo[anclas[indice]..fin];
        let cantidad = mensaje.chars().count();
        if total.saturating_add(cantidad) <= maximo {
            total += cantidad;
            elegidos.push(mensaje.to_owned());
        } else if elegidos.is_empty() {
            elegidos.push(recortar_mensaje(mensaje, maximo));
            break;
        } else {
            break;
        }
    }
    elegidos.reverse();
    elegidos.join("")
}

fn recortar_mensaje(mensaje: &str, maximo: usize) -> String {
    let Some((ancla, contenido)) = mensaje.split_once('\n') else {
        return recortar(mensaje, maximo);
    };
    let cantidad_ancla = ancla.chars().count() + 1;
    if cantidad_ancla >= maximo {
        return recortar(ancla, maximo);
    }
    let contenido_maximo = maximo - cantidad_ancla;
    let contenido: String = contenido
        .chars()
        .rev()
        .take(contenido_maximo)
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    format!("{ancla}\n{contenido}")
}

pub(crate) fn ruta_relativa(ubicacion: &str, base: &str, ruta: &str) -> Option<String> {
    let ruta = PathBuf::from(ruta);
    let ruta = if ruta.is_absolute() {
        ruta
    } else {
        PathBuf::from(base).join(ruta)
    };
    let ruta = normalizar_lexico(&ruta)?;
    let ruta_texto = ruta.to_string_lossy();
    if !esta_dentro_de(ubicacion, &ruta_texto) {
        return None;
    }
    let ubicacion = UbicacionConfig {
        ruta: ubicacion.to_owned(),
        tipo: String::new(),
        rama_principal: None,
    };
    let relativa = relativa(&ubicacion, &ruta_texto);
    (!relativa.is_empty()).then_some(relativa)
}

fn normalizar_lexico(ruta: &Path) -> Option<PathBuf> {
    let absoluta = if ruta.is_absolute() {
        ruta.to_path_buf()
    } else {
        std::path::absolute(ruta).ok()?
    };
    let mut resultado = PathBuf::new();
    for parte in absoluta.components() {
        match parte {
            Component::CurDir => {}
            Component::ParentDir => {
                if !resultado.pop() {
                    resultado.push(parte.as_os_str());
                }
            }
            _ => resultado.push(parte.as_os_str()),
        }
    }
    Some(resultado)
}

fn donde_prueba(ubicacion: &crate::modelo::Ubicacion, carpeta: &str) -> String {
    if !esta_dentro_de(&ubicacion.carpeta, carpeta) {
        return ".".into();
    }
    let raiz = UbicacionConfig {
        ruta: ubicacion.carpeta.clone(),
        tipo: String::new(),
        rama_principal: None,
    };
    let relativa = relativa(&raiz, carpeta);
    if relativa.is_empty() { ".".into() } else { relativa }
}

pub(super) fn ruta_absoluta(raiz: &Path, ruta: &str) -> Option<PathBuf> {
    normalizar_lexico(&raiz.join(ruta))
}

pub(super) fn archivo_sucio(sucios: &[String], ruta: &str) -> bool {
    let ruta = normalizar(ruta);
    sucios.iter().any(|sucio| {
        let sucio_normalizado = normalizar(sucio);
        if sucio.ends_with(['/', '\\']) {
            ruta == sucio_normalizado
                || ruta.starts_with(&format!("{sucio_normalizado}/"))
        } else {
            ruta == sucio_normalizado
        }
    })
}
