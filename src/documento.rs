use anyhow::{Context, Result, bail};
use serde::{Serialize, de::DeserializeOwned};

pub fn serializar<T: Serialize>(enc: &T, cuerpo: &str) -> Result<String> {
    let toml = toml::to_string(enc).context("serializar el encabezado TOML")?;
    Ok(format!("+++\n{toml}+++\n\n{cuerpo}\n"))
}

pub fn parsear<T: DeserializeOwned>(texto: &str) -> Result<(T, String)> {
    let (apertura, resto) = texto.split_once('\n').context("falta el encabezado TOML")?;
    if apertura.trim_end_matches('\r') != "+++" {
        bail!("falta la apertura del encabezado TOML");
    }
    let mut inicio = 0;
    for linea in resto.split_inclusive('\n') {
        let fin = inicio + linea.len();
        if linea.trim_end_matches(['\r', '\n']) == "+++" {
            let despues = &resto[fin..];
            if let Some(cuerpo) = despues.strip_prefix("\r\n").or_else(|| despues.strip_prefix('\n')) {
                // Una línea +++ también puede formar parte de un valor TOML multilínea.
                if let Ok(tabla) = toml::from_str::<toml::Table>(&resto[..inicio]) {
                    let enc = tabla.try_into().context("leer los campos del encabezado TOML")?;
                    let salto = if apertura.ends_with('\r') { "\r\n" } else { "\n" };
                    return Ok((enc, cuerpo.strip_suffix(salto).unwrap_or(cuerpo).to_owned()));
                }
            }
        }
        inicio = fin;
    }
    bail!("encabezado TOML inválido o sin cierre")
}
