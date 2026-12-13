use std::env;
use std::future::Future;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

use super::proveedor::{ErrorDisponibilidad, Proveedor, Respuesta};
use crate::indice::Uso;
use crate::secretos::Filtro;

const VERSION_ANTHROPIC: &str = "2023-06-01";
const MAX_TOKENS_ANTHROPIC_DEFECTO: u32 = 8192;
const URL_OPENAI_DEFECTO: &str = "https://api.openai.com/v1";
const URL_ANTHROPIC_DEFECTO: &str = "https://api.anthropic.com";
const URL_GEMINI_DEFECTO: &str = "https://generativelanguage.googleapis.com";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProtocoloHttp {
    Openai,
    Anthropic,
    Gemini,
}

#[derive(Clone, Debug)]
pub struct ProveedorHttp {
    pub protocolo: ProtocoloHttp,
    pub modelo: String,
    pub url_base: String,
    pub api_key_env: Option<String>,
    pub limite_seg: u64,
    pub max_tokens: Option<u32>,
    pub precio_entrada_1m: Option<f64>,
    pub precio_salida_1m: Option<f64>,
}

impl ProveedorHttp {
    pub fn desde_openai(
        modelo: String,
        url_base: Option<String>,
        api_key_env: Option<String>,
        limite_seg: u64,
        max_tokens: Option<u32>,
    ) -> Self {
        let es_url_defecto = url_base.is_none();
        let url_base = limpiar_url_base(url_base.as_deref().unwrap_or(URL_OPENAI_DEFECTO));
        let api_key_env = match api_key_env {
            Some(var) => Some(var),
            None if es_url_defecto => Some("OPENAI_API_KEY".to_owned()),
            None => None,
        };
        Self {
            protocolo: ProtocoloHttp::Openai,
            modelo,
            url_base,
            api_key_env,
            limite_seg,
            max_tokens,
            precio_entrada_1m: None,
            precio_salida_1m: None,
        }
    }

    pub fn desde_anthropic(
        modelo: String,
        url_base: Option<String>,
        api_key_env: Option<String>,
        limite_seg: u64,
        max_tokens: Option<u32>,
    ) -> Self {
        Self {
            protocolo: ProtocoloHttp::Anthropic,
            modelo,
            url_base: limpiar_url_base(url_base.as_deref().unwrap_or(URL_ANTHROPIC_DEFECTO)),
            api_key_env: api_key_env.or_else(|| Some("ANTHROPIC_API_KEY".to_owned())),
            limite_seg,
            max_tokens: max_tokens.or(Some(MAX_TOKENS_ANTHROPIC_DEFECTO)),
            precio_entrada_1m: None,
            precio_salida_1m: None,
        }
    }

    pub fn desde_gemini(
        modelo: String,
        url_base: Option<String>,
        api_key_env: Option<String>,
        limite_seg: u64,
        max_tokens: Option<u32>,
    ) -> Self {
        Self {
            protocolo: ProtocoloHttp::Gemini,
            modelo,
            url_base: limpiar_url_base(url_base.as_deref().unwrap_or(URL_GEMINI_DEFECTO)),
            api_key_env: api_key_env.or_else(|| Some("GEMINI_API_KEY".to_owned())),
            limite_seg,
            max_tokens,
            precio_entrada_1m: None,
            precio_salida_1m: None,
        }
    }

    pub fn con_precios(mut self, entrada_1m: Option<f64>, salida_1m: Option<f64>) -> Self {
        self.precio_entrada_1m = entrada_1m;
        self.precio_salida_1m = salida_1m;
        self
    }

    fn resolver_api_key(&self) -> Result<Option<String>> {
        let Some(var) = &self.api_key_env else {
            return Ok(None);
        };
        match env::var(var) {
            Ok(valor) => {
                let limpia = valor.trim();
                if limpia.is_empty() {
                    bail!("La variable de entorno {var} está vacía.");
                }
                Ok(Some(limpia.to_owned()))
            }
            Err(_) => bail!(
                "Falta la variable de entorno {var} para usar el modelo `{}`.",
                self.modelo
            ),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn enviar(
        protocolo: ProtocoloHttp,
        modelo: String,
        url_base: String,
        api_key: Option<String>,
        limite_seg: u64,
        max_tokens: Option<u32>,
        precio_entrada_1m: Option<f64>,
        precio_salida_1m: Option<f64>,
        instrucciones: String,
        nombre_proveedor: String,
    ) -> Result<Respuesta> {
        let cliente = reqwest::Client::builder()
            .timeout(Duration::from_secs(limite_seg.max(1)))
            .build()
            .context("crear el cliente HTTP del escriba")?;

        let (url, peticion) = match protocolo {
            ProtocoloHttp::Openai => {
                let url = format!("{url_base}/chat/completions");
                let mut cuerpo = json!({
                    "model": modelo,
                    "messages": [{ "role": "user", "content": instrucciones }],
                });
                if let Some(tope) = max_tokens {
                    cuerpo["max_tokens"] = json!(tope);
                }
                let mut req = cliente.post(&url).json(&cuerpo);
                if let Some(clave) = api_key.as_deref() {
                    req = req.bearer_auth(clave);
                }
                (url, req)
            }
            ProtocoloHttp::Anthropic => {
                let url = format!("{url_base}/v1/messages");
                let cuerpo = json!({
                    "model": modelo,
                    "max_tokens": max_tokens.unwrap_or(MAX_TOKENS_ANTHROPIC_DEFECTO),
                    "messages": [{ "role": "user", "content": instrucciones }],
                });
                let mut req = cliente
                    .post(&url)
                    .header("anthropic-version", VERSION_ANTHROPIC)
                    .json(&cuerpo);
                if let Some(clave) = api_key.as_deref() {
                    req = req.header("x-api-key", clave);
                }
                (url, req)
            }
            ProtocoloHttp::Gemini => {
                let url = format!("{url_base}/v1beta/models/{modelo}:generateContent");
                let mut cuerpo = json!({
                    "contents": [{ "role": "user", "parts": [{ "text": instrucciones }] }],
                });
                if let Some(tope) = max_tokens {
                    cuerpo["generationConfig"] = json!({ "maxOutputTokens": tope });
                }
                let mut req = cliente.post(&url).json(&cuerpo);
                if let Some(clave) = api_key.as_deref() {
                    req = req.header("x-goog-api-key", clave);
                }
                (url, req)
            }
        };

        let respuesta = match peticion.send().await {
            Ok(respuesta) => respuesta,
            Err(error) => {
                let detalle = Filtro::nuevo().filtrar(&error.to_string()).texto;
                return Err(anyhow::Error::new(ErrorDisponibilidad::Proceso(format!(
                    "error de red al llamar a {nombre_proveedor} ({url}): {detalle}"
                ))));
            }
        };

        let estado = respuesta.status();
        let texto_cuerpo = respuesta
            .text()
            .await
            .with_context(|| format!("leer respuesta HTTP de {nombre_proveedor}"))?;

        if !estado.is_success() {
            let codigo = estado.as_u16();
            let detalle = extraer_detalle_error(&texto_cuerpo);
            let mensaje = format!("{nombre_proveedor} respondió HTTP {codigo}: {detalle}");
            if es_estado_disponibilidad(codigo) {
                return Err(anyhow::Error::new(ErrorDisponibilidad::Proceso(mensaje)));
            }
            bail!("{mensaje}");
        }

        let json: Value = serde_json::from_str(&texto_cuerpo)
            .with_context(|| format!("interpretar respuesta JSON de {nombre_proveedor}"))?;
        let mut salida = match protocolo {
            ProtocoloHttp::Openai => parsear_openai(&json)?,
            ProtocoloHttp::Anthropic => parsear_anthropic(&json)?,
            ProtocoloHttp::Gemini => parsear_gemini(&json)?,
        };
        if salida.uso.costo_usd.is_none() {
            salida.uso.costo_usd = calcular_costo(
                salida.uso.tokens_entrada,
                salida.uso.tokens_salida,
                precio_entrada_1m,
                precio_salida_1m,
            );
        }
        Ok(salida)
    }
}

impl Proveedor for ProveedorHttp {
    fn nombre(&self) -> String {
        let prefijo = match self.protocolo {
            ProtocoloHttp::Openai => "openai",
            ProtocoloHttp::Anthropic => "anthropic",
            ProtocoloHttp::Gemini => "gemini",
        };
        format!("{prefijo}:{}", self.modelo)
    }

    fn completar(&self, instrucciones: &str) -> Result<Respuesta> {
        let api_key = self.resolver_api_key()?;
        let instrucciones = Filtro::nuevo().filtrar(instrucciones).texto;
        let futuro = Self::enviar(
            self.protocolo,
            self.modelo.clone(),
            self.url_base.clone(),
            api_key,
            self.limite_seg,
            self.max_tokens,
            self.precio_entrada_1m,
            self.precio_salida_1m,
            instrucciones,
            self.nombre(),
        );
        ejecutar_bloqueante(futuro)
    }
}

fn calcular_costo(
    tokens_entrada: u64,
    tokens_salida: u64,
    precio_entrada_1m: Option<f64>,
    precio_salida_1m: Option<f64>,
) -> Option<f64> {
    if precio_entrada_1m.is_none() && precio_salida_1m.is_none() {
        return None;
    }
    let entrada = (tokens_entrada as f64 / 1_000_000.0) * precio_entrada_1m.unwrap_or(0.0);
    let salida = (tokens_salida as f64 / 1_000_000.0) * precio_salida_1m.unwrap_or(0.0);
    Some(entrada + salida)
}

fn limpiar_url_base(url: &str) -> String {
    url.trim().trim_end_matches('/').to_owned()
}

fn es_estado_disponibilidad(codigo: u16) -> bool {
    matches!(codigo, 429 | 502 | 503 | 504 | 529)
}

fn ejecutar_bloqueante<F>(futuro: F) -> Result<Respuesta>
where
    F: Future<Output = Result<Respuesta>> + Send + 'static,
{
    let correr = move || -> Result<Respuesta> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .context("iniciar el runtime HTTP del escriba")?;
        rt.block_on(futuro)
    };
    if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::spawn(correr)
            .join()
            .map_err(|_| anyhow!("el hilo HTTP del escriba terminó de forma inesperada"))?
    } else {
        correr()
    }
}

fn extraer_detalle_error(cuerpo: &str) -> String {
    let bruto = serde_json::from_str::<Value>(cuerpo)
        .ok()
        .and_then(|json| {
            json.get("error")
                .and_then(|err| err.get("message").and_then(Value::as_str).map(str::to_owned))
                .or_else(|| {
                    json.get("error")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .or_else(|| {
                    json.get("message")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
        })
        .unwrap_or_else(|| cuerpo.trim().to_owned());
    let filtrado = Filtro::nuevo().filtrar(&bruto).texto;
    let recorte: String = filtrado.chars().take(600).collect();
    if recorte.is_empty() {
        "sin detalle".to_owned()
    } else {
        recorte
    }
}

fn parsear_openai(json: &Value) -> Result<Respuesta> {
    let contenido = json
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("message"))
        .and_then(|msg| msg.get("content"))
        .context("la respuesta de OpenAI no contiene choices[0].message.content")?;

    let texto = match contenido {
        Value::String(texto) => texto.clone(),
        Value::Array(partes) => {
            let mut acumulado = String::new();
            for parte in partes {
                let tipo = parte.get("type").and_then(Value::as_str);
                if matches!(tipo, None | Some("text") | Some("output_text"))
                    && let Some(fragmento) = parte.get("text").and_then(Value::as_str)
                {
                    acumulado.push_str(fragmento);
                }
            }
            acumulado
        }
        _ => bail!("choices[0].message.content tiene un formato no compatible"),
    };

    let uso = json.get("usage");
    Ok(Respuesta {
        texto,
        uso: Uso {
            tokens_entrada: uso
                .and_then(|u| u.get("prompt_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0),
            tokens_salida: uso
                .and_then(|u| u.get("completion_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0),
            costo_usd: None,
        },
    })
}

fn parsear_anthropic(json: &Value) -> Result<Respuesta> {
    let bloques = json
        .get("content")
        .and_then(Value::as_array)
        .context("la respuesta de Anthropic no contiene content")?;
    let mut texto = String::new();
    let mut hubo_texto = false;
    for bloque in bloques {
        if bloque.get("type").and_then(Value::as_str) == Some("text")
            && let Some(fragmento) = bloque.get("text").and_then(Value::as_str)
        {
            texto.push_str(fragmento);
            hubo_texto = true;
        }
    }
    if !hubo_texto {
        bail!("la respuesta de Anthropic no contiene bloques de texto");
    }

    let uso = json.get("usage");
    let tokens_entrada = uso
        .and_then(|u| u.get("input_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .saturating_add(
            uso.and_then(|u| u.get("cache_creation_input_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0),
        )
        .saturating_add(
            uso.and_then(|u| u.get("cache_read_input_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0),
        );
    let tokens_salida = uso
        .and_then(|u| u.get("output_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);

    Ok(Respuesta {
        texto,
        uso: Uso {
            tokens_entrada,
            tokens_salida,
            costo_usd: None,
        },
    })
}

fn parsear_gemini(json: &Value) -> Result<Respuesta> {
    let partes = json
        .get("candidates")
        .and_then(Value::as_array)
        .and_then(|candidatos| candidatos.first())
        .and_then(|candidato| candidato.get("content"))
        .and_then(|contenido| contenido.get("parts"))
        .and_then(Value::as_array)
        .context("la respuesta de Gemini no contiene candidates[0].content.parts")?;

    let mut texto = String::new();
    let mut hubo_texto = false;
    for parte in partes {
        if parte.get("thought").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        if let Some(fragmento) = parte.get("text").and_then(Value::as_str) {
            texto.push_str(fragmento);
            hubo_texto = true;
        }
    }
    if !hubo_texto {
        bail!("la respuesta de Gemini no contiene partes de texto");
    }

    let meta = json.get("usageMetadata");
    let tokens_entrada = meta
        .and_then(|u| u.get("promptTokenCount"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let candidatos = meta
        .and_then(|u| u.get("candidatesTokenCount"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let pensamientos = meta
        .and_then(|u| u.get("thoughtsTokenCount"))
        .and_then(Value::as_u64)
        .unwrap_or(0);

    Ok(Respuesta {
        texto,
        uso: Uso {
            tokens_entrada,
            tokens_salida: candidatos.saturating_add(pensamientos),
            costo_usd: None,
        },
    })
}

#[cfg(test)]
mod pruebas {
    use axum::Router;
    use axum::http::StatusCode;
    use axum::routing::post;

    use super::*;

    #[test]
    fn http_429_se_clasifica_como_error_de_disponibilidad() {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let dir = listener.local_addr().unwrap();
                tx.send(dir).unwrap();
                let app = Router::new().route(
                    "/v1/chat/completions",
                    post(|| async {
                        (
                            StatusCode::TOO_MANY_REQUESTS,
                            r#"{"error":{"message":"rate limit"}}"#,
                        )
                    }),
                );
                let _ = axum::serve(listener, app).await;
            });
        });
        let direccion = rx.recv().unwrap();

        let proveedor = ProveedorHttp::desde_openai(
            "gpt-4o-mini".into(),
            Some(format!("http://{direccion}/v1")),
            None,
            10,
            None,
        );
        let err = proveedor
            .completar("hola")
            .expect_err("HTTP 429 debe fallar");
        assert!(
            err.to_string().contains("HTTP 429"),
            "debe reflejar HTTP 429 del servidor mock: {err:#}"
        );
        assert!(
            err.downcast_ref::<ErrorDisponibilidad>().is_some(),
            "se esperaba ErrorDisponibilidad y se obtuvo: {err:#}"
        );
    }
}
