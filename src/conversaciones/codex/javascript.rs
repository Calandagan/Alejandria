use std::collections::HashMap;
use std::str::Chars;
use std::sync::LazyLock;

use regex::Regex;

pub(super) enum Accion {
    Comando(String),
    Parche(String),
    /// `tools.write_stdin` sobre un proceso que cedió el turno. Ocupa una posición
    /// en la lista de salidas igual que un comando.
    Consulta(u64),
}

static TOKENS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?sx)
        //[^\r\n]* | /\* .*? \*/
        | "(?:\\.|[^"\\])*" | '(?:\\.|[^'\\])*' | `(?:\\.|[^`\\])*`
        | [\w$]+ | [^\s]
        "#,
    )
    .expect("regex de tokens JavaScript válida")
});

/// Lo que el JS de un `exec` pide a las herramientas, en el orden en que aparece.
pub(super) struct Guion {
    pub acciones: Vec<Accion>,
    /// El JS usa `Promise.all` o `Promise.allSettled`: las llamadas corren a la vez y, si faltan
    /// salidas, no se sabe cuáles son las que faltan.
    pub en_paralelo: bool,
}

pub(super) fn leer(js: &str) -> Guion {
    // Solo se leen argumentos literales (o variables con una asignación literal previa).
    // Un parche, comentario o cadena no se ejecuta.
    let tokens: Vec<_> = TOKENS
        .find_iter(js)
        .map(|t| t.as_str())
        .filter(|t| !t.starts_with("//") && !t.starts_with("/*"))
        .collect();
    let en_paralelo = tokens
        .windows(3)
        .any(|t| matches!(t, ["Promise", ".", "all" | "allSettled"]));
    // Variables cuyo último valor visto hasta este punto del código es un literal.
    let mut variables = HashMap::new();
    let mut acciones = Vec::new();
    for i in 0..tokens.len() {
        match &tokens[i..] {
            ["tools", ".", "exec_command", "(", argumentos @ ..] => {
                if let Some(comando) = valor_de_clave(argumentos, "cmd")
                    .and_then(|valor| resolver(valor, &variables))
                {
                    acciones.push(Accion::Comando(comando));
                }
            }
            ["tools", ".", "write_stdin", "(", argumentos @ ..] => {
                // Solo un número literal identifica el proceso. Una variable no se resuelve.
                if let Some(sesion) = valor_de_clave(argumentos, "session_id")
                    .and_then(|valor| valor.parse().ok())
                {
                    acciones.push(Accion::Consulta(sesion));
                }
            }
            ["tools", ".", "apply_patch", "(", valor, ")", ..] => {
                if let Some(parche) = resolver(valor, &variables) {
                    acciones.push(Accion::Parche(parche));
                }
            }
            _ => seguir_asignacion(&tokens, i, &mut variables),
        }
    }
    Guion { acciones, en_paralelo }
}

/// Un argumento es un literal, o un identificador cuya última asignación fue un literal.
fn resolver(token: &str, variables: &HashMap<&str, String>) -> Option<String> {
    leer_literal(token).or_else(|| variables.get(token).cloned())
}

/// Anota qué literal tiene cada variable. `const x = "…"`, `let x = "…"` y `var x = "…"` son,
/// para esto, la misma asignación que `x = "…"` más adelante: cuenta lo último que se le asignó.
/// Cualquier otra asignación (`x = a + b`, `x += "…"`) borra la variable, porque dejaría de valer
/// el literal anterior y atribuir un valor viejo sería peor que no leer nada.
fn seguir_asignacion<'a>(
    tokens: &[&'a str],
    i: usize,
    variables: &mut HashMap<&'a str, String>,
) {
    let nombre = tokens[i];
    let es_identificador = nombre.starts_with(|c: char| c.is_alphabetic() || c == '_' || c == '$');
    // `objeto.nombre = …` es una propiedad, no la variable.
    if !es_identificador || (i > 0 && tokens[i - 1] == ".") {
        return;
    }
    let resto = &tokens[i + 1..];
    // Operadores compuestos (`+=`, `||=`, `??=`): la tokenización los parte en símbolos sueltos.
    let operadores = resto
        .iter()
        .take(2)
        .take_while(|t| matches!(**t, "+" | "-" | "*" | "/" | "%" | "&" | "|" | "^" | "?"))
        .count();
    match &resto[operadores..] {
        ["=", ..] if operadores > 0 => {
            variables.remove(nombre);
        }
        // `==`, `===` y las funciones flecha (`=>`) no asignan.
        ["=", "=" | ">", ..] => {}
        ["=", valor, despues @ ..] => match literal_completo(valor, despues) {
            Some(texto) => {
                variables.insert(nombre, texto);
            }
            None => {
                variables.remove(nombre);
            }
        },
        _ => {}
    }
}

/// El literal solo vale si es toda la expresión: `"a" + x` o `"a".trim()` no son `"a"`.
fn literal_completo(valor: &str, despues: &[&str]) -> Option<String> {
    let cierra = match despues.first() {
        None => true,
        Some(&siguiente) => {
            matches!(siguiente, ";" | "," | "}" | ")")
                || (siguiente.starts_with(|c: char| c.is_alphanumeric() || c == '_' || c == '$')
                    && !matches!(siguiente, "in" | "instanceof" | "of"))
        }
    };
    if cierra { leer_literal(valor) } else { None }
}

/// Devuelve el token del valor de `clave` en el objeto literal que abre `argumentos`. En la forma
/// abreviada `{clave}` el valor es el identificador con el mismo nombre que la clave.
fn valor_de_clave<'a>(argumentos: &[&'a str], clave: &str) -> Option<&'a str> {
    let mut tokens = argumentos.strip_prefix(&["{"])?;
    let mut profundidad = 0;
    let mut busca_clave = true;
    while let Some((&token, resto)) = tokens.split_first() {
        if profundidad == 0 {
            if token == "}" {
                return None;
            }
            if busca_clave && (token == clave || leer_literal(token).as_deref() == Some(clave)) {
                return match resto {
                    [":", valor, "," | "}", ..] => Some(valor),
                    // `{cmd}` equivale a `{cmd: cmd}`, pero solo con la clave sin comillas.
                    ["," | "}", ..] if token == clave => Some(token),
                    _ => None,
                };
            }
            busca_clave = token == ",";
        }
        match token {
            "{" | "[" | "(" => profundidad += 1,
            "}" | "]" | ")" if profundidad > 0 => profundidad -= 1,
            _ => {}
        }
        tokens = resto;
    }
    None
}

fn leer_literal(token: &str) -> Option<String> {
    let comilla = token.chars().next()?;
    if !matches!(comilla, '"' | '\'' | '`') {
        return None;
    }
    let interior = token.strip_prefix(comilla)?.strip_suffix(comilla)?;
    if comilla == '"' && let Ok(texto) = serde_json::from_str(token) {
        return Some(texto);
    }
    let mut texto = String::with_capacity(interior.len());
    let mut chars = interior.chars();
    while let Some(c) = chars.next() {
        if comilla == '`' && c == '$' && chars.as_str().starts_with('{') {
            return None;
        }
        if c != '\\' {
            texto.push(c);
            continue;
        }
        let c = match chars.next()? {
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            'b' => '\u{8}',
            'f' => '\u{c}',
            'v' => '\u{b}',
            '0' => '\0',
            'x' => hexadecimal(&mut chars, 2)?,
            'u' if chars.as_str().starts_with('{') => {
                let (digitos, resto) = chars.as_str()[1..].split_once('}')?;
                chars = resto.chars();
                char::from_u32(u32::from_str_radix(digitos, 16).ok()?)?
            }
            'u' => hexadecimal(&mut chars, 4)?,
            '\n' => continue,
            '\r' => {
                if chars.as_str().starts_with('\n') {
                    chars.next();
                }
                continue;
            }
            otro => otro,
        };
        texto.push(c);
    }
    Some(texto)
}

fn hexadecimal(chars: &mut Chars<'_>, longitud: usize) -> Option<char> {
    let mut valor = 0;
    for _ in 0..longitud {
        valor = valor * 16 + chars.next()?.to_digit(16)?;
    }
    char::from_u32(valor)
}
