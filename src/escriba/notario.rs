//! Regla del notario: nada entra en un cambio o en una ficha sin una fuente que se pueda comprobar.
//!
//! Un texto se divide en unidades (párrafos, ítems de lista, títulos y bloques de código) y cada
//! unidad que afirma algo necesita una cita `[fuente: X]` válida o la marca `(deducción)`.

use std::collections::{BTreeSet, HashSet};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

/// Máximo de caracteres de una ficha.
pub(crate) const LIMITE_FICHA: usize = 4_000;
const SECCIONES_FICHA: [[&str; 3]; 2] = [
    ["Qué es", "Componentes", "Estado y reglas clave"],
    ["What it is", "Components", "Current state and key rules"],
];
const APERTURAS_CITA: [&str; 2] = ["[fuente:", "[source:"];
const MARCAS_DEDUCCION: [&str; 3] = ["(deducción)", "(deduction)", "(inference)"];
const LARGO_FRAGMENTO: usize = 60;

pub(crate) fn contiene_marca_cita(texto: &str) -> bool {
    APERTURAS_CITA
        .iter()
        .any(|apertura| texto.contains(apertura))
}

#[derive(Deserialize)]
pub(super) struct RedaccionCambio {
    pub(super) titulo: String,
    pub(super) cuerpo: String,
    pub(super) componentes: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Clase {
    Parrafo,
    Item,
    Titulo,
    Codigo,
}

impl Clase {
    fn nombre(self) -> &'static str {
        match self {
            Clase::Parrafo => "párrafo",
            Clase::Item => "ítem de lista",
            Clase::Titulo => "título",
            Clase::Codigo => "bloque de código",
        }
    }

    /// Los párrafos y los ítems afirman cosas: necesitan fuente. Un título solo rotula y un
    /// bloque de código solo transcribe; sus citas, si las hay, se validan igual.
    fn exige_cita(self) -> bool {
        matches!(self, Clase::Parrafo | Clase::Item)
    }
}

struct Unidad {
    clase: Clase,
    texto: String,
}

/// Cerca de un bloque de código: tres o más `` ` `` o `~` seguidos.
#[derive(Clone, Copy)]
struct Cerca {
    caracter: char,
    largo: usize,
}

/// Valida que cada párrafo, ítem de lista y título del texto cite solo referencias de
/// `refs_validas` y que cada párrafo e ítem lleve una cita o `(deducción)`.
///
/// - Cada ítem de lista (`- `, `* `, `+ `, `1. `) es su propia unidad; las líneas sangradas que le
///   siguen son parte del ítem.
/// - Solo son títulos las líneas `#{1,6} `; no necesitan cita, pero si traen una, se valida.
/// - Un bloque de código cercado no necesita cita; las que tenga se validan igual.
/// - Una cita puede separar varias referencias con `,` o `;`: cada una debe ser válida.
pub fn validar_redaccion(
    cuerpo: &str,
    refs_validas: &HashSet<String>,
) -> std::result::Result<(), String> {
    let mut contadores = [0usize; 4];
    let unidades = unidades(cuerpo)?;
    if unidades.iter().any(|unidad| unidad.clase == Clase::Codigo) {
        return Err("los bloques de código cercados no están permitidos".into());
    }
    for unidad in unidades {
        let numero = &mut contadores[unidad.clase as usize];
        *numero += 1;
        let texto = unidad.texto.trim();
        // Un ítem sin texto (`-`), un título vacío o un bloque de código vacío no dicen nada.
        if texto.is_empty() {
            continue;
        }
        let donde = format!("el {} {} («{}»)", unidad.clase.nombre(), numero, fragmento(texto));
        let escaneo = escanear(texto);
        for interior in &escaneo.citas {
            let referencias = separar_referencias(interior, refs_validas);
            if referencias.is_empty() {
                return Err(format!("{donde} contiene una cita de fuente vacía"));
            }
            if let Some(invalida) = referencias.iter().copied().find(|referencia| !refs_validas.contains(*referencia)) {
                return Err(format!("{donde} cita una referencia no válida: {invalida}"));
            }
        }
        if escaneo.incompleta {
            return Err(format!("{donde} contiene una cita de fuente incompleta"));
        }
        if unidad.clase.exige_cita()
            && escaneo.citas.is_empty()
            && !MARCAS_DEDUCCION.iter().any(|marca| texto.contains(marca))
        {
            return Err(format!("{donde} no incluye una fuente válida ni (deducción)/(inference)"));
        }
    }
    Ok(())
}

pub(super) fn validar_redaccion_cambio(
    texto: &str,
    referencias: &HashSet<String>,
    componentes_permitidos: &[String],
) -> Result<RedaccionCambio> {
    let limpio = quitar_envoltorio_codigo(texto);
    let redaccion: RedaccionCambio =
        serde_json::from_str(limpio).context("la respuesta del proveedor no es un JSON de cambio válido")?;
    ensure!(!redaccion.titulo.trim().is_empty(), "el título está vacío");
    ensure!(
        redaccion.titulo.chars().count() <= 120,
        "el título supera los 120 caracteres"
    );
    ensure!(
        !redaccion.titulo.contains(['\n', '\r']),
        "el título debe ocupar una sola línea"
    );
    ensure!(
        !contiene_marca_cita(&redaccion.titulo),
        "el título no puede incluir marcas de cita"
    );
    ensure!(!redaccion.cuerpo.trim().is_empty(), "el cuerpo está vacío");
    for componente in &redaccion.componentes {
        ensure!(
            componentes_permitidos.iter().any(|permitido| permitido == componente),
            "el componente no pertenece al proyecto: {componente}"
        );
    }
    validar_redaccion(&redaccion.cuerpo, referencias).map_err(anyhow::Error::msg)?;
    Ok(redaccion)
}

/// Valida la respuesta del modelo para una ficha y devuelve el texto listo para guardar: sin el
/// bloque de código que los modelos suelen poner alrededor del Markdown, con las tres secciones,
/// con un máximo de `LIMITE_FICHA` caracteres y con todas sus citas válidas.
pub(crate) fn validar_ficha(respuesta: &str, referencias: &HashSet<String>) -> Result<String> {
    // Sin desenvolver, una ficha entera dentro de una cerca pasaría por «bloque de código» y
    // saltaría la regla del notario.
    let texto = quitar_envoltorio_codigo(respuesta).trim().to_owned();
    let largo = texto.chars().count();
    ensure!(
        largo <= LIMITE_FICHA,
        "la ficha supera el máximo de {LIMITE_FICHA} caracteres (tiene {largo})"
    );
    ensure!(
        SECCIONES_FICHA
            .iter()
            .any(|grupo| grupo.iter().all(|seccion| texto.contains(seccion))),
        "la ficha no contiene las secciones esperadas (Qué es / Componentes / Estado y reglas clave, o en inglés)"
    );
    validar_redaccion(&texto, referencias).map_err(anyhow::Error::msg)?;
    Ok(texto)
}

/// Quita un solo envoltorio exterior de cerca, sin eliminar cercas que sean parte del contenido.
pub(crate) fn quitar_envoltorio_codigo(texto: &str) -> &str {
    let texto = texto.trim();
    let lineas: Vec<_> = texto.lines().collect();
    let Some(primera) = lineas.first().copied() else {
        return texto;
    };
    let Some(ultima) = lineas.last().copied() else {
        return texto;
    };
    let Some(abierta) = abre_cerca(primera) else {
        return texto;
    };
    if lineas.len() < 2
        || !cierra_cerca(ultima, abierta)
        || lineas[1..lineas.len() - 1]
            .iter()
            .any(|linea| cerca_de_primer_nivel(linea))
    {
        return texto;
    }
    let Some(inicio) = texto.find('\n').map(|posicion| posicion + 1) else {
        return texto;
    };
    let Some(fin) = texto.rfind('\n') else {
        return texto;
    };
    texto[inicio..fin].trim()
}

/// Referencias citadas en `texto`, ya separadas (`[fuente: a, b]` da `a` y `b`).
pub(crate) fn citas_en(texto: &str, refs_validas: &HashSet<String>) -> BTreeSet<String> {
    escanear(texto)
        .citas
        .into_iter()
        .flat_map(|interior| separar_referencias(interior, refs_validas))
        .map(str::to_owned)
        .collect()
}

/// Como `citas_en`, pero en el orden en que aparecen en `texto` y sin repetir.
pub(crate) fn citas_en_orden(texto: &str, refs_validas: &HashSet<String>) -> Vec<String> {
    let mut vistas = HashSet::new();
    escanear(texto)
        .citas
        .into_iter()
        .flat_map(|interior| separar_referencias(interior, refs_validas))
        .filter(|referencia| vistas.insert(*referencia))
        .map(str::to_owned)
        .collect()
}

struct Escaneo<'a> {
    /// Lo que hay dentro de cada `[fuente: …]`, sin espacios en los extremos.
    citas: Vec<&'a str>,
    /// Hay un `[fuente:` sin su `]`.
    incompleta: bool,
}

fn escanear(texto: &str) -> Escaneo<'_> {
    let mut citas = Vec::new();
    let mut incompleta = false;
    let mut resto = texto;
    while let Some((inicio, largo_apertura)) = APERTURAS_CITA
        .iter()
        .filter_map(|apertura| resto.find(apertura).map(|pos| (pos, apertura.len())))
        .min_by_key(|&(pos, _)| pos)
    {
        let despues = &resto[inicio + largo_apertura..];
        let Some(fin) = despues.find(']') else {
            incompleta = true;
            break;
        };
        citas.push(despues[..fin].trim());
        resto = &despues[fin + 1..];
    }
    Escaneo { citas, incompleta }
}

/// Las referencias de una cita. Si todo el interior ya es una referencia válida se toma entero:
/// una ruta de documento puede llevar comas. Si no, se separa por `,` y `;`.
fn separar_referencias<'a>(interior: &'a str, refs_validas: &HashSet<String>) -> Vec<&'a str> {
    if refs_validas.contains(interior) {
        return vec![interior];
    }
    interior
        .split([',', ';'])
        .map(str::trim)
        .filter(|referencia| !referencia.is_empty())
        .collect()
}

/// Divide el texto en unidades. Las líneas de un bloque de código se leen tal cual: dentro de
/// él no hay títulos ni ítems.
fn unidades(cuerpo: &str) -> std::result::Result<Vec<Unidad>, String> {
    let normalizado = cuerpo.replace("\r\n", "\n").replace('\r', "\n");
    let mut unidades = Vec::new();
    let mut actual: Option<Unidad> = None;
    let mut cerca: Option<Cerca> = None;
    for linea in normalizado.lines() {
        if let Some(abierta) = cerca {
            if cierra_cerca(linea, abierta) {
                cerca = None;
                unidades.extend(actual.take());
            } else if let Some(codigo) = actual.as_mut() {
                if !codigo.texto.is_empty() {
                    codigo.texto.push('\n');
                }
                codigo.texto.push_str(linea);
            }
            continue;
        }
        if let Some(abierta) = abre_cerca(linea) {
            unidades.extend(actual.take());
            cerca = Some(abierta);
            actual = Some(Unidad { clase: Clase::Codigo, texto: String::new() });
            continue;
        }
        let recortada = linea.trim();
        if recortada.is_empty() || es_regla_horizontal(recortada) {
            unidades.extend(actual.take());
        } else if let Some(titulo) = texto_de_titulo(linea) {
            unidades.extend(actual.take());
            unidades.push(Unidad { clase: Clase::Titulo, texto: titulo.to_owned() });
        } else if let Some(texto_item) = texto_de_item(linea) {
            unidades.extend(actual.take());
            actual = Some(Unidad { clase: Clase::Item, texto: texto_item.to_owned() });
        } else {
            // Una línea sangrada continúa el ítem; una sin sangría después de un ítem es un
            // párrafo nuevo y necesita su propia cita, para que no se cuele bajo la del ítem.
            let sangrada = linea.starts_with([' ', '\t']);
            let continua = actual
                .as_ref()
                .is_some_and(|unidad| unidad.clase == Clase::Parrafo || (unidad.clase == Clase::Item && sangrada));
            if continua && let Some(unidad) = actual.as_mut() {
                unidad.texto.push('\n');
                unidad.texto.push_str(recortada);
            } else {
                unidades.extend(actual.take());
                actual = Some(Unidad { clase: Clase::Parrafo, texto: recortada.to_owned() });
            }
        }
    }
    if cerca.is_some() {
        return Err("hay un bloque de código cercado sin cerrar".into());
    }
    unidades.extend(actual);
    Ok(unidades)
}

/// Indica si la línea puede abrir una cerca Markdown al nivel superior.
fn cerca_de_primer_nivel(linea: &str) -> bool {
    let sangria = linea.chars().take_while(|caracter| *caracter == ' ').count();
    sangria <= 3 && abre_cerca(linea).is_some()
}

/// El texto de un título, si la línea es `#`…`######` seguido de un espacio y empieza en la
/// primera columna. `#algo` y `####### algo` no son títulos.
fn texto_de_titulo(linea: &str) -> Option<&str> {
    let almohadillas = linea.bytes().take_while(|byte| *byte == b'#').count();
    let resto = linea[almohadillas..].strip_prefix([' ', '\t'])?;
    (1..=6).contains(&almohadillas).then_some(resto)
}

/// El texto de un ítem de lista, si la línea empieza (tras la sangría) con `-`, `*`, `+`, `1.` o
/// `1)` seguidos de un espacio o del fin de la línea.
fn texto_de_item(linea: &str) -> Option<&str> {
    let sin_sangria = linea.trim_start();
    let fin_de_marca = |resto: &str| resto.is_empty() || resto.starts_with([' ', '\t']);
    for marca in ['-', '*', '+'] {
        if let Some(resto) = sin_sangria.strip_prefix(marca)
            && fin_de_marca(resto)
        {
            return Some(resto.trim());
        }
    }
    let digitos = sin_sangria.bytes().take_while(u8::is_ascii_digit).count();
    if digitos > 0
        && let Some(resto) = sin_sangria[digitos..].strip_prefix(['.', ')'])
        && fin_de_marca(resto)
    {
        return Some(resto.trim());
    }
    None
}

/// `---`, `***` o `___` (con o sin espacios entre los caracteres): separa, no afirma nada.
fn es_regla_horizontal(linea: &str) -> bool {
    let mut caracteres = linea.chars().filter(|caracter| !caracter.is_whitespace());
    let Some(primero) = caracteres.next() else {
        return false;
    };
    matches!(primero, '-' | '*' | '_')
        && caracteres.clone().count() >= 2
        && caracteres.all(|caracter| caracter == primero)
}

fn abre_cerca(linea: &str) -> Option<Cerca> {
    let sin_sangria = linea.trim_start();
    let caracter = sin_sangria.chars().next().filter(|caracter| matches!(caracter, '`' | '~'))?;
    let largo = sin_sangria.chars().take_while(|c| *c == caracter).count();
    // ```` ```x``` ```` en una sola línea es código en línea, no una cerca.
    if largo < 3 || (caracter == '`' && sin_sangria[largo..].contains('`')) {
        return None;
    }
    Some(Cerca { caracter, largo })
}

fn cierra_cerca(linea: &str, abierta: Cerca) -> bool {
    let linea = linea.trim();
    linea.chars().count() >= abierta.largo && linea.chars().all(|caracter| caracter == abierta.caracter)
}

/// Primeros caracteres de la unidad, en una línea, para que el mensaje de error diga cuál es.
fn fragmento(texto: &str) -> String {
    let una_linea = texto.split_whitespace().collect::<Vec<_>>().join(" ");
    if una_linea.chars().count() <= LARGO_FRAGMENTO {
        return una_linea;
    }
    let mut corto: String = una_linea.chars().take(LARGO_FRAGMENTO).collect();
    corto.push('…');
    corto
}

#[cfg(test)]
mod pruebas_notario {
    use super::validar_redaccion_cambio;
    use std::collections::HashSet;

    fn cambio(titulo: &str) -> String {
        serde_json::json!({
            "titulo": titulo,
            "cuerpo": "Hecho comprobado [fuente: acta:A-1].",
            "componentes": ["motor"]
        })
        .to_string()
    }

    #[test]
    fn admite_titulos_de_hasta_120_caracteres() {
        let referencias = HashSet::from(["acta:A-1".to_owned()]);
        let titulo = "x".repeat(120);
        assert!(validar_redaccion_cambio(&cambio(&titulo), &referencias, &["motor".into()]).is_ok());
    }

    #[test]
    fn rechaza_titulos_multilinea_y_marcas_de_cita() {
        let referencias = HashSet::from(["acta:A-1".to_owned()]);
        for titulo in ["dos\nlíneas", "Cita [fuente: acta:A-1]"] {
            assert!(
                validar_redaccion_cambio(&cambio(titulo), &referencias, &["motor".into()]).is_err(),
                "se aceptó el título {titulo:?}"
            );
        }
    }
}
