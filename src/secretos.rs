use std::cmp::Reverse;
use std::fmt::{self, Write};
use std::path::Path;
use std::sync::LazyLock;

use anyhow::Context;
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use regex::Regex;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TipoSecreto {
    LlavePrivada,
    Jwt,
    TokenProveedor,
    LlaveAws,
    Contrasena,
    Bearer,
    CadenaConexion,
}

impl fmt::Display for TipoSecreto {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::LlavePrivada => "llave_privada",
            Self::Jwt => "jwt",
            Self::TokenProveedor => "token_proveedor",
            Self::LlaveAws => "llave_aws",
            Self::Contrasena => "contrasena",
            Self::Bearer => "bearer",
            Self::CadenaConexion => "cadena_conexion",
        })
    }
}

pub struct Filtrado {
    pub texto: String,
    pub eliminados: Vec<TipoSecreto>,
}

struct Reglas {
    formatos: [(TipoSecreto, Regex); 4],
    contrasena: Regex,
    contrasena_es: Regex,
    autorizacion: Regex,
    inicio_llave_privada: Regex,
}

const LITERALES_DE_CODIGO: &[&str] = &[
    "null", "none", "nil", "undefined", "true", "false", "str", "string", "int", "bool", "bytes",
    "any", "object",
];

static REGLAS: LazyLock<Reglas> = LazyLock::new(|| Reglas {
    formatos: [
        (
            TipoSecreto::Jwt,
            r"\beyJ[A-Za-z0-9_-]+={0,2}\.[A-Za-z0-9_-]+={0,2}\.[A-Za-z0-9_-]+={0,2}",
        ),
        (
            TipoSecreto::TokenProveedor,
            concat!(
                r"\b(?:sk-[A-Za-z0-9_-]{20,}|gh[pousr]_[A-Za-z0-9_]{20,}",
                r"|github_pat_[A-Za-z0-9_]{20,}|xox[baprs]-[A-Za-z0-9-]{10,}|AIza[A-Za-z0-9_-]{35}",
                r"|glpat-[A-Za-z0-9_-]{16,}|(?:sk_(?:live|test)_|rk_live_|whsec_|hf_|npm_)[A-Za-z0-9]{16,}",
                r"|ya29\.[A-Za-z0-9._-]{20,}|SG\.[A-Za-z0-9_-]{16,}\.[A-Za-z0-9_-]{20,}",
                r"|[MNO][A-Za-z0-9_-]{22,27}\.[A-Za-z0-9_-]{6,7}\.[A-Za-z0-9_-]{27,})",
            ),
        ),
        (TipoSecreto::LlaveAws, r"\b(?:AKIA|ASIA)[A-Z0-9]{16}\b"),
        (
            TipoSecreto::CadenaConexion,
            concat!(
                r"\b[A-Za-z][A-Za-z0-9+.-]*://",
                r#"[^:/@\s<>"']*:[^/@\s<>"']+@"#,
                r#"(?:(?:\[[0-9A-Fa-f:.%]+\]|[^:/?#\s<>"',;(){}\[\]]+)[^\s<>"',;(){}\[\]]*)?"#,
            ),
        ),
    ]
    .map(|(tipo, patron)| (tipo, Regex::new(patron).expect("regex de secreto válida"))),
    contrasena: Regex::new(concat!(
        r"(?i)\b(?:contrase[ñn]a[ \t]+es[ \t]*:|",
        r"(?:(?:(?:[a-z0-9]+[_-]+)*(?:",
        r"password|passphrase|passwd|pwd|pass|(?:client[_-]?)?secret|(?:api|access|private|secret|signing|master|encryption|auth)[_-]?key|credentials?|token",
        r"|contrase[ñn]a|clave[_-]+(?:secreta|privada|api)",
        // La transición de minúscula a mayúscula marca el inicio de la clave en camelCase.
        r"|(?-i:[A-Za-z0-9]*[a-z](?:Password|Passphrase|Passwd|Pwd|(?:Client)?Secret|",
        r"(?:Api|Access|Private|Secret|Signing|Master|Encryption|Auth)Key|Credentials?|Token|Contrase[ñn]a))",
        r")|(?:[a-z0-9]+[_-]+)+key)(?:[_-]+[a-z0-9]+)*|clave[ \t]+(?:secreta|privada|de[ \t]+api)",
        r#")\b["']?[ \t]*[:=])[ \t]*"#,
        r#"(?P<valor>"(?:[^"\\\r\n]|\\[^\r\n])*"|'(?:[^'\\\r\n]|\\[^\r\n])*'|[^\s"',;<>})\]]+)"#,
    ))
    .expect("regex de contraseña válida"),
    contrasena_es: Regex::new(concat!(
        r"(?i)\bcontrase[ñn]a[ \t]+es[ \t]*:?[ \t]*",
        r#"(?P<valor>"(?:[^"\\\r\n]|\\[^\r\n])*"|'(?:[^'\\\r\n]|\\[^\r\n])*'|[^\s"',;<>})\]]+)"#,
    ))
    .expect("regex de contraseña en español válida"),
    autorizacion: Regex::new(concat!(
        r#"(?:\b(?i:bearer)[ \t]+(?P<bearer>[A-Za-z0-9._~+/-]+=*)"#,
        r#"|(?i:\bauthorization["']?[ \t]*:[ \t]*["']?basic)[ \t]+(?P<basic>[A-Za-z0-9+/]+={0,2}))"#,
    ))
    .expect("regex de autorización válida"),
    inicio_llave_privada: Regex::new(r"-----BEGIN ((?:[A-Z0-9]+ )*PRIVATE KEY(?: BLOCK)?)-----")
        .expect("regex de llave privada válida"),
});

struct Coincidencia {
    inicio: usize,
    fin: usize,
    tipo: TipoSecreto,
}

pub struct Filtro {
    reglas: &'static Reglas,
}

impl Filtro {
    pub fn nuevo() -> Filtro {
        Self { reglas: &REGLAS }
    }

    pub fn filtrar(&self, texto: &str) -> Filtrado {
        let mut coincidencias = self.llaves_privadas(texto);
        for (tipo, regex) in &self.reglas.formatos {
            coincidencias.extend(regex.find_iter(texto).map(|valor| Coincidencia {
                inicio: valor.start(),
                fin: valor.end(),
                tipo: *tipo,
            }));
        }
        coincidencias.extend(self.reglas.contrasena.captures_iter(texto).filter_map(
            |capturas| {
                let valor = capturas.name("valor").expect("captura de contraseña");
                // Las comillas delimitan el valor y se conservan en el resultado.
                let comillas = usize::from(valor.as_str().starts_with(['"', '\'']));
                if comillas == 0
                    && (valor.as_str().starts_with(['=', '>'])
                        || LITERALES_DE_CODIGO
                            .iter()
                            .any(|literal| valor.as_str().eq_ignore_ascii_case(literal)))
                {
                    return None;
                }
                let inicio = valor.start() + comillas;
                let fin = valor.end() - comillas;
                // Una segunda pasada debe conservar la marca que produjo la primera.
                if let Some(marca) = marca_de_secreto(&texto[inicio..])
                    && (marca.len() == fin - inicio || (comillas == 0 && valor.as_str() == "[secreto"))
                {
                    return None;
                }
                (inicio < fin).then_some(Coincidencia {
                    inicio,
                    fin,
                    tipo: TipoSecreto::Contrasena,
                })
            },
        ));
        coincidencias.extend(self.reglas.contrasena_es.captures_iter(texto).filter_map(
            |capturas| {
                let valor = capturas.name("valor")?;
                let comillas = usize::from(valor.as_str().starts_with(['"', '\'']));
                let inicio = valor.start() + comillas;
                let fin = valor.end().saturating_sub(comillas);
                if let Some(marca) = marca_de_secreto(&texto[inicio..])
                    && (marca.len() == fin - inicio || (comillas == 0 && valor.as_str() == "[secreto"))
                {
                    return None;
                }
                (inicio < fin).then_some(Coincidencia {
                    inicio,
                    fin,
                    tipo: TipoSecreto::Contrasena,
                })
            },
        ));
        for capturas in self.reglas.autorizacion.captures_iter(texto) {
            let (valor, tipo) = if let Some(basic) = capturas.name("basic") {
                (basic, TipoSecreto::Contrasena)
            } else if capturas["bearer"].len() >= 16 {
                (
                    capturas.get(0).expect("coincidencia Bearer"),
                    TipoSecreto::Bearer,
                )
            } else {
                continue;
            };
            coincidencias.push(Coincidencia {
                inicio: valor.start(),
                fin: valor.end(),
                tipo,
            });
        }
        // Una detección específica precede a una asignación genérica del mismo valor.
        coincidencias.sort_unstable_by_key(|c| {
            (c.inicio, Reverse(c.fin), c.tipo == TipoSecreto::Contrasena)
        });

        let mut filtrado = Filtrado {
            texto: String::with_capacity(texto.len()),
            eliminados: Vec::new(),
        };
        let mut copiado = 0;
        let mut coincidencias = coincidencias.into_iter().peekable();
        while let Some(mut secreto) = coincidencias.next() {
            // Se cubre el tramo completo cuando dos reglas detectan el mismo valor.
            while let Some(solapada) = coincidencias.next_if(|c| c.inicio < secreto.fin) {
                secreto.fin = secreto.fin.max(solapada.fin);
            }
            filtrado.texto.push_str(&texto[copiado..secreto.inicio]);
            write!(filtrado.texto, "[secreto eliminado: {}]", secreto.tipo)
                .expect("escritura en String");
            filtrado.eliminados.push(secreto.tipo);
            copiado = secreto.fin;
        }
        filtrado.texto.push_str(&texto[copiado..]);
        filtrado
    }

    fn llaves_privadas(&self, texto: &str) -> Vec<Coincidencia> {
        let mut coincidencias = Vec::new();
        let mut posicion = 0;
        while let Some(capturas) = self.reglas.inicio_llave_privada.captures_at(texto, posicion) {
            let apertura = capturas.get(0).expect("inicio de llave privada");
            let cierre = format!("-----END {}-----", &capturas[1]);
            let fin = texto[apertura.end()..]
                .find(&cierre)
                .map_or(texto.len(), |indice| apertura.end() + indice + cierre.len());
            coincidencias.push(Coincidencia {
                inicio: apertura.start(),
                fin,
                tipo: TipoSecreto::LlavePrivada,
            });
            posicion = fin;
        }
        coincidencias
    }
}

fn marca_de_secreto(texto: &str) -> Option<&str> {
    let (tipo, resto) = texto.strip_prefix("[secreto eliminado: ")?.split_once(']')?;
    match tipo {
        "llave_privada" | "jwt" | "token_proveedor" | "llave_aws" | "contrasena" | "bearer"
        | "cadena_conexion" => Some(&texto[..texto.len() - resto.len()]),
        _ => None,
    }
}

#[derive(Clone)]
pub struct Exclusiones {
    globs: GlobSet,
}

impl Exclusiones {
    pub fn desde(patrones: &[String], hogar: &Path) -> anyhow::Result<Exclusiones> {
        let hogar = ruta_normalizada(&hogar.to_string_lossy());
        let hogar_escapado = globset::escape(&hogar);
        let mut globs = GlobSetBuilder::new();
        for patron in patrones.iter().map(String::as_str).chain(["**/.dev.vars"]) {
            let normalizado = ruta_normalizada(patron);
            let expandido = match normalizado.strip_prefix("~/") {
                Some(resto) => format!("{}/{resto}", hogar_escapado.trim_end_matches('/')),
                None if normalizado == "~" => hogar_escapado.clone(),
                None => normalizado,
            };
            globs.add(
                GlobBuilder::new(&expandido)
                    .literal_separator(true)
                    .build()
                    .with_context(|| format!("patrón de exclusión inválido: {patron}"))?,
            );
        }
        Ok(Self {
            globs: globs.build().context("compilar exclusiones")?,
        })
    }

    pub fn excluida(&self, ruta: &Path) -> bool {
        self.globs.is_match(ruta_normalizada(&ruta.to_string_lossy()))
    }
}

fn ruta_normalizada(ruta: &str) -> String {
    let normalizada = ruta.replace('\\', "/").to_lowercase();
    let sin_prefijo = match normalizada
        .strip_prefix("//?/")
        .or_else(|| normalizada.strip_prefix("/?/"))
    {
        Some(resto) => match resto.strip_prefix("unc/") {
            Some(unc) => format!("//{unc}"),
            None => resto.to_owned(),
        },
        None => normalizada,
    };
    colapsar_ruta_lexica(&sin_prefijo)
}

/// Colapsa `.`, `..` y barras repetidas sin perder la raíz (`//` UNC, `/` POSIX o unidad `c:`)
/// ni comodines de glob (`**`, `*`, `?`, `[`).
fn colapsar_ruta_lexica(ruta: &str) -> String {
    let (prefijo, resto) = if let Some(unc) = ruta.strip_prefix("//") {
        ("//", unc)
    } else if let Some(absoluta) = ruta.strip_prefix('/') {
        ("/", absoluta)
    } else {
        ("", ruta)
    };

    let mut partes: Vec<&str> = Vec::new();
    for parte in resto.split('/') {
        match parte {
            "" | "." => {}
            ".." => {
                let puede_subir = partes.last().is_some_and(|anterior| {
                    *anterior != ".."
                        && !anterior.contains(['*', '?', '['])
                        && !(prefijo.is_empty() && partes.len() == 1 && es_unidad_windows(anterior))
                });
                if puede_subir {
                    partes.pop();
                } else if prefijo.is_empty()
                    && !partes.first().is_some_and(|primera| es_unidad_windows(primera))
                {
                    partes.push("..");
                }
            }
            otra => partes.push(otra),
        }
    }

    if partes.is_empty() {
        return prefijo.to_owned();
    }
    let cuerpo = partes.join("/");
    if prefijo.is_empty() {
        cuerpo
    } else {
        format!("{prefijo}{cuerpo}")
    }
}

fn es_unidad_windows(segmento: &str) -> bool {
    let bytes = segmento.as_bytes();
    bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

pub fn recortar(texto: &str, max: usize) -> String {
    match texto.char_indices().nth(max) {
        Some((fin, _)) => format!("{} [recortado]", &texto[..fin]),
        None => texto.to_owned(),
    }
}
