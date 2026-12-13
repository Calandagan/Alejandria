use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use alejandria::config::Config;
use alejandria::conversaciones::{
    Lector, Rol, Tokens, codificar_carpeta_claude, es_prueba, guardar_copia, leer_copia,
    listar_copias, mensajes_de_copia,
};
use alejandria::conversaciones::{
    antigravity::{LectorAntigravity, espacio_de_trabajo}, claude_code::LectorClaudeCode,
    codex::LectorCodex, opencode::LectorOpenCode,
};
use alejandria::indice::TipoDoc;
use alejandria::secretos::Filtro;
use regex::RegexSet;
use rusqlite::Connection;
use ruzstd::encoding::{CompressionLevel, compress_to_vec};
use serde_json::{Value, json};

const JWT: &str = "eyJcanario.cargaFicticia.firmaFicticia";

fn fixture(nombre: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(nombre)
}

fn codex() -> LectorCodex {
    LectorCodex { raiz: PathBuf::new(), archivadas: None, dias: 3 }
}

fn patrones() -> RegexSet {
    RegexSet::new(["pytest", "cargo test"]).unwrap()
}

#[test]
fn los_patrones_configurados_distinguen_pruebas_de_rutas() {
    let ruta = Path::new(env!("CARGO_MANIFEST_DIR")).join("alejandria.example.toml");
    let config = Config::cargar(&ruta).unwrap();
    let patrones = RegexSet::new(config.exclusiones.patrones_pruebas).unwrap();
    let casos = [
        ("node --test web/tests", true),
        ("npm test", true),
        ("npm run test", true),
        ("npm --prefix web test", true),
        ("npm --prefix apps/panel-pc/web test", true),
        ("npx vitest run", true),
        ("pnpm test", true),
        ("vitest run", true),
        ("git add web/vitest.config.ts", false),
        ("git add tests/pytest.ini", false),
        ("code tests/test_unittest_helpers.py", false),
        (r"code web\vitest.config.ts", false),
        (r#"code ".pytest_cache""#, false),
        ("tarea CONFIG=vitest", false),
        ("tarea uno dos tres cuatro cinco pytest", false),
        ("npm install -D vitest", false),
        ("pnpm add -D vitest", false),
        ("pip install pytest", false),
        ("code vitest.config.ts", false),
        ("code pytest.ini", false),
        ("pytest -q", true),
        ("python -m pytest tests", true),
        ("py -m pytest tests", true),
        ("uv run pytest", true),
        ("pnpm exec vitest run", true),
        ("pnpm dlx vitest run", true),
        ("./herramienta vitest run", false),
        ("npx ./herramienta vitest run", false),
        ("python -m CONFIG=ejemplo pytest", false),
    ];
    let discrepancias: Vec<_> = casos
        .into_iter()
        .filter(|(comando, esperado)| es_prueba(comando, &patrones) != *esperado)
        .collect();
    assert!(discrepancias.is_empty(), "{discrepancias:?}");
}

#[test]
fn r10_reconoce_los_interpretes_y_gestores_de_pruebas() {
    let ruta = Path::new(env!("CARGO_MANIFEST_DIR")).join("alejandria.example.toml");
    let config = Config::cargar(&ruta).unwrap();
    let patrones = RegexSet::new(config.exclusiones.patrones_pruebas).unwrap();
    let casos = [
        ("python3 -m pytest", true),
        ("py -3 -m pytest tests", true),
        ("py -3.12 -m pytest", true),
        (r".venv\Scripts\python.exe -m pytest -q", true),
        (".venv/bin/python -m pytest", true),
        (r"C:\proyecto\.venv\Scripts\python.exe -m pytest", true),
        ("poetry run pytest", true),
        ("pnpm vitest run", true),
        ("yarn vitest", true),
        ("bunx vitest run", true),
        ("pip install pytest", false),
        ("python -m pip install pytest", false),
        ("npm install -D vitest", false),
        ("code pytest.ini", false),
        (".venv/bin/python -m ./script pytest", false),
    ];
    let discrepancias: Vec<_> = casos
        .into_iter()
        .filter(|(comando, esperado)| es_prueba(comando, &patrones) != *esperado)
        .collect();
    assert!(discrepancias.is_empty(), "{discrepancias:?}");
}

#[test]
fn codex_guarda_contadores_de_eventos_reconocidos_y_desconocidos() {
    let conversacion = sesion_sintetica(&codex(), &[
        json!({
            "timestamp": "2026-12-05T12:00:00Z",
            "type": "session_meta",
            "payload": {"id": "sesion", "cwd": "C:/proyecto"}
        }),
        json!({
            "timestamp": "2026-12-05T12:00:01Z",
            "type": "event_msg",
            "payload": {"type": "misterioso"}
        }),
        json!({
            "timestamp": "2026-12-05T12:00:02Z",
            "type": "response_item",
            "payload": {"type": "evento_nuevo"}
        }),
        mensaje_codex(),
    ]);
    let temporal = tempfile::tempdir().unwrap();
    let (ruta, _) = guardar_copia(&conversacion, "proyecto", &Filtro::nuevo(), temporal.path()).unwrap();
    let encabezado = fs::read_to_string(ruta).unwrap();

    assert!(encabezado.contains("reconocidos"));
    assert!(encabezado.contains("no_reconocidos"));
    assert!(encabezado.contains("event_msg/misterioso"));
    assert!(encabezado.contains("response_item/evento_nuevo"));
}

#[test]
fn lee_codex() {
    let lector = codex();
    let c = lector.leer(&fixture("codex_min.jsonl"), &patrones()).unwrap().unwrap();
    assert_eq!(lector.herramienta(), "codex");
    assert_eq!(c.sesion, "sesion-codex");
    assert_eq!(c.cwd, r"F:\Atlas");
    assert_eq!(c.modelo.as_deref(), Some("gpt-5.5"));
    assert_eq!(c.mensajes.len(), 2);
    assert_eq!((c.mensajes[0].n, c.mensajes[0].rol), (1, Rol::Usuario));
    assert_eq!((c.mensajes[1].n, c.mensajes[1].rol), (2, Rol::Asistente));
    assert_eq!(c.ediciones[0].ruta, "apps/panel-pc/a.py");
    assert_eq!(c.ediciones[0].n_mensaje, 2);
    assert_eq!(c.pruebas.len(), 1);
    assert_eq!(c.pruebas[0].comando, "pytest tests/test_a.py");
    assert_eq!(c.pruebas[0].n_mensaje, 2);
    assert!(c.pruebas[0].extracto.contains("2 passed"));
    assert_eq!(c.tokens, Some(Tokens { entrada: 130, salida: 28 }));
}

#[test]
fn lee_claude_code() {
    let lector = LectorClaudeCode { raiz: PathBuf::new() };
    let c = lector.leer(&fixture("claude_code_min.jsonl"), &patrones()).unwrap().unwrap();
    assert_eq!(lector.herramienta(), "claude_code");
    assert_eq!(c.sesion, "claude_code_min");
    assert_eq!(c.cwd, r"D:\Trabajo\Motor de Datos");
    assert_eq!(c.rama.as_deref(), Some("main"));
    assert_eq!(c.modelo.as_deref(), Some("claude-ficticio"));
    assert_eq!(c.mensajes.len(), 2);
    assert_eq!(c.mensajes[0].texto, "Corrige el ejemplo.");
    assert_eq!(c.mensajes[1].texto, "Voy a corregirlo.");
    assert_eq!(c.ediciones[0].ruta, "src/a.rs");
    assert_eq!(c.ediciones[0].n_mensaje, 2);
    assert_eq!(c.pruebas.len(), 1);
    assert_eq!(c.pruebas[0].comando, "cargo test");
    assert_eq!(c.pruebas[0].n_mensaje, 2);
    assert!(c.pruebas[0].extracto.contains("2 passed"));
    assert_eq!(c.tokens, Some(Tokens { entrada: 31, salida: 17 }));
}

#[test]
fn ignora_linea_cortada() {
    let dir = tempfile::tempdir().unwrap();
    let ruta = dir.path().join("parcial.jsonl");
    let original = fs::read_to_string(fixture("codex_min.jsonl")).unwrap();
    let sin_salto = original.trim_end();
    assert!(serde_json::from_str::<serde_json::Value>(sin_salto.lines().last().unwrap()).is_err());
    fs::write(&ruta, sin_salto).unwrap();
    let c = codex().leer(&ruta, &patrones()).unwrap().unwrap();
    assert_eq!(c.sesion, "sesion-codex");
    assert_eq!(c.mensajes.len(), 2);
}

#[test]
fn recorta_mensaje_largo() {
    let dir = tempfile::tempdir().unwrap();
    let ruta = dir.path().join("larga.jsonl");
    let base = "á".repeat(3998);
    let texto = format!("{base} {JWT} {}", "b".repeat(20_000 - 4000 - JWT.len()));
    assert_eq!(texto.chars().count(), 20_000);
    let linea = json!({
        "timestamp": "2026-12-05T12:00:00Z", "type": "response_item", "payload": {
            "type": "message", "role": "user", "content": [{"type": "input_text", "text": texto}]
        }
    });
    fs::write(&ruta, linea.to_string()).unwrap();
    let c = codex().leer(&ruta, &patrones()).unwrap().unwrap();
    assert_eq!(c.mensajes[0].texto, format!("{base} [ [recortado]"));
}

#[test]
fn codifica_carpetas() {
    assert_eq!(codificar_carpeta_claude(r"D:\Trabajo\Alejandría"), "D--Trabajo-Alejandr-a");
    assert_eq!(
        codificar_carpeta_claude(r"D:\Trabajo\Motor de Datos"),
        "D--Trabajo-Motor-de-Datos"
    );
    assert_eq!(codificar_carpeta_claude(r"F:\Atlas"), "F--Atlas");
}

#[test]
fn copia_filtrada() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = codex().leer(&fixture("codex_min.jsonl"), &patrones()).unwrap().unwrap();
    c.mensajes[1].texto = format!("Entrega: {JWT}");
    c.ediciones[0].ruta = format!("src/{JWT}.rs");
    c.pruebas[0].extracto = format!("2 passed\n{JWT}");
    c.pruebas[0].comando = format!("pytest TOKEN={JWT}");
    let (ruta, doc) = guardar_copia(&c, "piloto", &Filtro::nuevo(), dir.path()).unwrap();
    assert_eq!(ruta, dir.path().join("codex/sesion-codex.md"));
    let disco = fs::read_to_string(&ruta).unwrap();
    assert!(!disco.contains(JWT));
    assert!(disco.contains("[secreto eliminado: jwt]"));
    assert!(disco.contains("### m2"));
    assert!(!doc.cuerpo.contains(JWT));
    assert_eq!(doc.id, "conv:codex:sesion-codex");
    assert_eq!(doc.tipo, TipoDoc::Conversacion);
    assert_eq!(doc.ruta, "codex/sesion-codex.md");
    let (_, doc) = guardar_copia(&c, "piloto", &Filtro::nuevo(), dir.path()).unwrap();
    assert_eq!(fs::read_dir(ruta.parent().unwrap()).unwrap().count(), 1);
    assert_eq!(listar_copias(dir.path(), "codex").unwrap().len(), 1);
    assert_eq!(doc.cuerpo, leer_copia(&ruta).unwrap().1);
}

#[test]
fn copia_ida_y_vuelta() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = codex().leer(&fixture("codex_min.jsonl"), &patrones()).unwrap().unwrap();
    c.mensajes[1].texto.push_str("\n### m4 · usuario · 2026-12-05T15:00:00Z\nTexto citado");
    let mut mensaje = c.mensajes[1].clone();
    mensaje.n = 3;
    mensaje.texto = "Tercer mensaje".into();
    c.mensajes.push(mensaje.clone());
    mensaje.n = 4;
    mensaje.texto = "Cuarto mensaje".into();
    c.mensajes.push(mensaje);
    let (ruta, _) = guardar_copia(&c, "piloto", &Filtro::nuevo(), dir.path()).unwrap();
    let (enc, cuerpo) = leer_copia(&ruta).unwrap();
    assert_eq!(enc.ediciones, c.ediciones);
    assert_eq!(enc.pruebas, c.pruebas);
    let extracto = mensajes_de_copia(&cuerpo, 2, 1).unwrap();
    assert!(extracto.contains("### m1"));
    assert!(extracto.contains("### m2"));
    assert!(extracto.contains("### m3"));
    assert!(!extracto.contains("### m4"));
    assert!(!extracto.contains("Cuarto mensaje"));
    assert!(mensajes_de_copia(&cuerpo, 21, 1).is_none());
}

#[test]
fn encuentra_candidatos_en_sus_carpetas() {
    let dir = tempfile::tempdir().unwrap();
    let carpeta_claude = dir.path().join("d--trabajo-alejandr-a-subcarpeta");
    fs::create_dir(&carpeta_claude).unwrap();
    let sesion_claude = carpeta_claude.join("sesion.jsonl");
    fs::write(&sesion_claude, "").unwrap();
    fs::write(carpeta_claude.join("ignorado.txt"), "").unwrap();
    let lector = LectorClaudeCode { raiz: dir.path().to_owned() };
    assert_eq!(lector.candidatos(&[r"D:\Trabajo\Alejandría".into()]).unwrap(), [sesion_claude]);
}

#[test]
fn sesion_sin_mensajes_devuelve_none() {
    let dir = tempfile::tempdir().unwrap();
    let ruta = dir.path().join("vacia.jsonl");
    fs::write(&ruta, r#"{"type":"session_meta","payload":{"id":"vacia"}}"#).unwrap();
    let claude = LectorClaudeCode { raiz: dir.path().to_owned() };
    assert!(claude.leer(&ruta, &patrones()).unwrap().is_none());
    assert!(codex().leer(&ruta, &patrones()).unwrap().is_none());
}

#[test]
fn codex_enlaza_function_call_y_filtra_antes_de_extraer() {
    let dir = tempfile::tempdir().unwrap();
    let ruta = dir.path().join("prueba.jsonl");
    let prefijo = "á".repeat(1184);
    let primeras_lineas = (0..20)
        .map(|n| format!("línea {n}"))
        .collect::<Vec<_>>()
        .join("\n");
    let salida = format!("{primeras_lineas}\n{JWT} {prefijo}");
    let lineas = [
        json!({
            "type": "response_item", "payload": {
                "type": "message", "role": "assistant",
                "content": [{"type": "output_text", "text": format!("TOKEN={JWT}")}]
            }
        }),
        json!({
            "type": "event_msg", "payload": {
                "type": "token_count",
                "info": {"total_token_usage": {"input_tokens": 1, "output_tokens": 1}}
            }
        }),
        json!({
            "type": "response_item", "payload": {
                "type": "function_call", "call_id": "otro", "name": "apply_patch",
                "arguments": r#"{"patch":"*** Add File: src/b.rs\n+texto\n*** Delete File: src/c.rs\n"}"#
            }
        }),
        json!({
            "type": "response_item", "payload": {
                "type": "function_call", "call_id": "otro-input", "name": "apply_patch",
                "arguments": r#"{"input":"*** Update File: src/d.rs\n"}"#
            }
        }),
        json!({
            "type": "response_item", "payload": {
                "type": "function_call", "call_id": "pruebas", "name": "exec_command",
                "arguments": r#"{"cmd":"cargo test"}"#
            }
        }),
        json!({
            "type": "response_item", "payload": {
                "type": "function_call_output", "call_id": "pruebas", "output": salida
            }
        }),
        json!({
            "type": "event_msg", "payload": {
                "type": "token_count",
                "info": {"total_token_usage": {"input_tokens": 5, "output_tokens": 8}}
            }
        }),
    ];
    fs::write(&ruta, lineas.map(|v| v.to_string()).join("\n")).unwrap();
    let c = codex().leer(&ruta, &patrones()).unwrap().unwrap();
    let rutas: Vec<_> = c.ediciones.iter().map(|e| e.ruta.as_str()).collect();
    assert_eq!(rutas, ["src/b.rs", "src/c.rs", "src/d.rs"]);
    assert_eq!(c.tokens, Some(Tokens { entrada: 5, salida: 8 }));
    assert_eq!(c.pruebas[0].comando, "cargo test");
    assert_eq!(c.pruebas[0].extracto.chars().count(), 1200);
    assert!(c.pruebas[0].extracto.starts_with("eliminado: jwt]"));
    assert!(c.pruebas[0].extracto.ends_with(&prefijo));
    let (ruta, _) = guardar_copia(&c, "piloto", &Filtro::nuevo(), dir.path()).unwrap();
    assert!(leer_copia(&ruta).unwrap().1.contains("TOKEN=[secreto eliminado: jwt]"));
}

fn sesion_sintetica(lector: &dyn Lector, lineas: &[Value]) -> alejandria::conversaciones::Conversacion {
    let dir = tempfile::tempdir().unwrap();
    let ruta = dir.path().join("sesion-sintetica.jsonl");
    let jsonl: Vec<_> = lineas.iter().map(Value::to_string).collect();
    fs::write(&ruta, jsonl.join("\n")).unwrap();
    lector.leer(&ruta, &patrones()).unwrap().unwrap()
}

fn mensaje_codex() -> Value {
    json!({
        "type": "response_item",
        "payload": {
            "type": "message", "role": "assistant",
            "content": [{"type": "output_text", "text": "Preparando la prueba."}]
        }
    })
}

fn exec_codex(js: &str) -> Value {
    json!({
        "type": "response_item",
        "payload": {"type": "custom_tool_call", "name": "exec", "call_id": "exec-1", "input": js}
    })
}

fn salida_exec_codex(output: Value) -> Value {
    json!({
        "type": "response_item",
        "payload": {"type": "custom_tool_call_output", "call_id": "exec-1", "output": output}
    })
}

#[test]
fn codex_exec_command_es_la_prueba_y_trae_salida() {
    let c = sesion_sintetica(&codex(), &[
        mensaje_codex(),
        exec_codex(r#"text(await tools.exec_command({cmd: "Get-Location"}))
text(await tools.exec_command({max_output_tokens:1700, cmd: "cargo test --test \"a\""}))
text(await tools.exec_command({cmd: 'pytest tests\\test_b.py'}))"#),
        salida_exec_codex(json!([
            {"type": "input_text", "text": "Script completed\nOutput:\n"},
            {"type": "input_text", "text": json!({"output": "ruta ficticia", "exit_code": 0}).to_string()},
            {"type": "input_text", "text": json!({"output": "falló una prueba\n", "exit_code": 1}).to_string()},
            {"type": "input_text", "text": json!({"output": "iniciando pytest", "session_id": 91}).to_string()}
        ])),
    ]);
    assert_eq!(c.pruebas.len(), 2);
    assert_eq!(c.pruebas[0].comando, "cargo test --test \"a\"");
    assert_eq!(c.pruebas[0].extracto, "falló una prueba");
    assert_eq!(serde_json::to_value(&c.pruebas[0]).unwrap()["exit_code"], 1);
    assert_eq!(c.pruebas[1].comando, r"pytest tests\test_b.py");
    assert_eq!(c.pruebas[1].extracto, "iniciando pytest");
    assert!(serde_json::to_value(&c.pruebas[1]).unwrap()["exit_code"].is_null());
}

#[test]
fn codex_apply_patch_no_es_prueba() {
    let c = sesion_sintetica(&codex(), &[
        mensaje_codex(),
        exec_codex(r#"text(await tools.apply_patch(`*** Begin Patch
*** Add File: docs/ejemplo.md
+Ejemplo: tools.exec_command({cmd:"cargo test"})
*** End Patch`))"#),
        salida_exec_codex(json!([{"type": "input_text", "text": "se aplicó el parche"}])),
    ]);
    assert!(c.pruebas.is_empty());
    assert_eq!(c.ediciones.len(), 1);
    assert_eq!(c.ediciones[0].ruta, "docs/ejemplo.md");
}

#[test]
fn codex_ruta_editada_termina_en_salto_escapado() {
    let c = sesion_sintetica(&codex(), &[
        mensaje_codex(),
        exec_codex(r#"text(await tools.exec_command({cmd: 'echo "*** Update File: falso.rs"'}))
text(await tools.apply_patch("*** Begin Patch\n*** Update File: src/a.rs  \n@@\n-a\n+b\n*** End Patch"))
text(await tools.apply_patch(`*** Begin Patch
*** Delete File: src/b.rs
*** End Patch`))"#),
    ]);
    let rutas: Vec<_> = c.ediciones.iter().map(|e| e.ruta.as_str()).collect();
    assert_eq!(rutas, ["src/a.rs", "src/b.rs"]);
}

#[test]
fn claude_code_usage_una_vez_por_mensaje() {
    let lector = LectorClaudeCode { raiz: PathBuf::new() };
    let c = sesion_sintetica(&lector, &[
        json!({"type": "assistant", "isSidechain": false, "message": {
            "id": "msg-1", "content": "Respuesta visible",
            "usage": {"input_tokens": 2, "cache_read_input_tokens": 3, "output_tokens": 5}
        }}),
        json!({"type": "assistant", "isSidechain": false, "message": {
            "id": "msg-2", "content": [], "usage": {"cache_read_input_tokens": 7}
        }}),
        json!({"type": "assistant", "isSidechain": false, "message": {
            "id": "msg-1", "content": [],
            "usage": {"input_tokens": 5, "cache_creation_input_tokens": 6, "cache_read_input_tokens": 8, "output_tokens": 13}
        }}),
    ]);
    assert_eq!(c.tokens, Some(Tokens { entrada: 26, salida: 13 }));
}

#[test]
fn claude_code_ignora_mensajes_inyectados() {
    let lector = LectorClaudeCode { raiz: PathBuf::new() };
    let mut lineas = vec![
        json!({"type": "user", "isSidechain": false, "message": {"content": "Mensaje real"}}),
        json!({"type": "user", "isSidechain": false, "isMeta": true, "message": {"content": "Metadato"}}),
        json!({"type": "user", "isSidechain": false, "isCompactSummary": true, "message": {"content": "Resumen"}}),
        json!({"type": "user", "isSidechain": false, "message": {"content": [{"type": "tool_result", "content": "Salida"}]}}),
    ];
    for etiqueta in ["task-notification", "wake", "relay", "system-reminder", "local-command-stdout", "local-command-caveat"] {
        lineas.push(json!({"type": "user", "isSidechain": false,
            "message": {"content": [{"type": "text", "text": format!("<{etiqueta}>inyectado</{etiqueta}>")}]}
        }));
    }
    lineas.push(json!({"type": "user", "isSidechain": false, "message": {"content": [
        {"type": "text", "text": "<system-reminder>inyectado</system-reminder>"},
        {"type": "text", "text": "Otro mensaje real"}
    ]}}));
    let c = sesion_sintetica(&lector, &lineas);
    let visibles: Vec<_> = c.mensajes.iter().map(|m| m.texto.as_str()).collect();
    assert_eq!(visibles, ["Mensaje real", "Otro mensaje real"]);
}

#[test]
fn codex_ignora_token_count_sin_info() {
    let c = sesion_sintetica(&codex(), &[
        mensaje_codex(),
        json!({"type": "event_msg", "payload": {"type": "token_count", "info": {
            "total_token_usage": {"input_tokens": 13, "output_tokens": 8}
        }}}),
        json!({"type": "event_msg", "payload": {"type": "token_count", "info": null}}),
    ]);
    assert_eq!(c.tokens, Some(Tokens { entrada: 13, salida: 8 }));
}

#[test]
fn recorta_comando_despues_de_filtrarlo() {
    let comando = format!("cargo test {} {JWT} {}", "a".repeat(263), "á".repeat(100));
    let c = sesion_sintetica(&codex(), &[
        mensaje_codex(),
        json!({"type": "response_item", "payload": {
            "type": "function_call", "name": "exec_command", "call_id": "prueba-larga",
            "arguments": json!({"cmd": comando}).to_string()
        }}),
        json!({"type": "response_item", "payload": {
            "type": "function_call_output", "call_id": "prueba-larga", "output": "ok"
        }}),
    ]);
    let comando = &c.pruebas[0].comando;
    assert_eq!(comando.chars().count(), 300);
    assert!(comando.contains("[secreto eliminado: jwt]"));
}

#[test]
fn codex_conserva_el_primer_session_meta() {
    let c = sesion_sintetica(&codex(), &[
        json!({"type": "session_meta", "payload": {"id": "original", "cwd": "D:/Ejemplo"}}),
        mensaje_codex(),
        json!({"type": "session_meta", "payload": {"id": "otro", "cwd": "D:/Otro"}}),
    ]);
    assert_eq!((c.sesion.as_str(), c.cwd.as_str()), ("original", "D:/Ejemplo"));
}

#[test]
fn claude_code_identifica_sesiones_por_archivo() {
    let lector = LectorClaudeCode { raiz: PathBuf::new() };
    let c = sesion_sintetica(&lector, &[
        json!({"type": "user", "isSidechain": false, "sessionId": "sesion-antigua",
            "message": {"content": "Mensaje de sesión reanudada"}
        }),
    ]);
    assert_eq!(c.sesion, "sesion-sintetica");
}

#[test]
fn listar_copias_salta_una_copia_danada() {
    let dir = tempfile::tempdir().unwrap();
    let c = sesion_sintetica(&codex(), &[mensaje_codex()]);
    let (sana, _) = guardar_copia(&c, "piloto", &Filtro::nuevo(), dir.path()).unwrap();
    fs::write(sana.with_file_name("a-danada.md"), "TOML inválido").unwrap();
    let copias = listar_copias(dir.path(), "codex").unwrap();
    assert_eq!(copias.len(), 1);
    assert_eq!(copias[0].0, sana);
}

#[test]
fn extracto_acepta_la_copia_anterior_sin_exit_code() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = sesion_sintetica(&codex(), &[mensaje_codex()]);
    c.pruebas.push(serde_json::from_value(json!({
        "comando": "cargo test", "extracto": "1 passed", "n_mensaje": 1
    })).unwrap());
    let (ruta, _) = guardar_copia(&c, "piloto", &Filtro::nuevo(), dir.path()).unwrap();
    let (enc, _) = leer_copia(&ruta).unwrap();
    assert_eq!(enc.pruebas, c.pruebas);
    assert!(serde_json::to_value(&enc.pruebas[0]).unwrap()["exit_code"].is_null());
}

// --- Falla A: salida de las pruebas largas de Codex ---

fn exec_con_id(id: &str, js: &str) -> Value {
    json!({
        "type": "response_item",
        "payload": {"type": "custom_tool_call", "name": "exec", "call_id": id, "input": js}
    })
}

fn salida_con_id(id: &str, output: Value) -> Value {
    json!({
        "type": "response_item",
        "payload": {"type": "custom_tool_call_output", "call_id": id, "output": output}
    })
}

fn salida_de_funcion(id: &str, output: Value) -> Value {
    json!({
        "type": "response_item",
        "payload": {"type": "function_call_output", "call_id": id, "output": output}
    })
}

fn llamada_wait(id: &str, celda: &str) -> Value {
    json!({
        "type": "response_item",
        "payload": {
            "type": "function_call", "name": "wait", "call_id": id,
            "arguments": json!({"cell_id": celda, "yield_time_ms": 10000}).to_string()
        }
    })
}

fn mensaje_asistente(texto: &str) -> Value {
    json!({
        "type": "response_item",
        "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": texto}]}
    })
}

fn texto(texto: &str) -> Value {
    json!({"type": "input_text", "text": texto})
}

fn encabezado_de_celda(texto_del_encabezado: &str) -> Value {
    texto(&format!("{texto_del_encabezado}\nWall time 1.0 seconds\nOutput:\n"))
}

fn cumplida(valor: Value) -> Value {
    json!({"status": "fulfilled", "value": valor})
}

#[test]
fn codex_all_settled_en_un_fragmento_con_arreglo() {
    let c = sesion_sintetica(&codex(), &[
        mensaje_codex(),
        exec_codex(r#"const r = await Promise.allSettled([
  tools.exec_command({cmd: "Get-Location"}),
  tools.exec_command({cmd: "cargo test --lib"}),
]);
text(JSON.stringify(r));"#),
        salida_exec_codex(json!([
            encabezado_de_celda("Script completed"),
            texto(&json!([
                cumplida(json!({"exit_code": 0, "output": "ruta ficticia"})),
                cumplida(json!({"exit_code": 101, "output": "test result: FAILED. 1 failed\n"})),
            ]).to_string()),
        ])),
    ]);
    assert_eq!(c.pruebas.len(), 1);
    assert_eq!(c.pruebas[0].comando, "cargo test --lib");
    assert_eq!(c.pruebas[0].extracto, "test result: FAILED. 1 failed");
    assert_eq!(c.pruebas[0].exit_code, Some(101));
}

#[test]
fn codex_all_settled_en_fragmentos_separados() {
    let c = sesion_sintetica(&codex(), &[
        mensaje_codex(),
        exec_codex(r#"const r = await Promise.allSettled([
  tools.exec_command({cmd: "cargo test --lib"}),
  tools.exec_command({cmd: "pytest -q"}),
]);"#),
        salida_exec_codex(json!([
            encabezado_de_celda("Script completed"),
            texto(&cumplida(json!({"exit_code": 0, "output": "salida de cargo"})).to_string()),
            texto(&cumplida(json!({"exit_code": 1, "output": "salida de pytest"})).to_string()),
        ])),
    ]);
    assert_eq!(c.pruebas.len(), 2);
    assert_eq!(
        (c.pruebas[0].comando.as_str(), c.pruebas[0].extracto.as_str(), c.pruebas[0].exit_code),
        ("cargo test --lib", "salida de cargo", Some(0))
    );
    assert_eq!(
        (c.pruebas[1].comando.as_str(), c.pruebas[1].extracto.as_str(), c.pruebas[1].exit_code),
        ("pytest -q", "salida de pytest", Some(1))
    );
}

#[test]
fn codex_entrada_rechazada_conserva_el_motivo() {
    let c = sesion_sintetica(&codex(), &[
        mensaje_codex(),
        exec_codex(r#"await Promise.allSettled([
  tools.exec_command({cmd: "cargo test"}),
  tools.exec_command({cmd: "pytest"}),
]);"#),
        salida_exec_codex(json!([
            encabezado_de_celda("Script completed"),
            texto(&json!([
                {"status": "rejected", "reason": "no se pudo lanzar el proceso"},
                cumplida(json!({"exit_code": 0, "output": "1 passed"})),
            ]).to_string()),
        ])),
    ]);
    assert_eq!(c.pruebas.len(), 2);
    assert_eq!(c.pruebas[0].extracto, "no se pudo lanzar el proceso");
    assert_eq!(c.pruebas[0].exit_code, None);
    assert_eq!(c.pruebas[1].extracto, "1 passed");
    assert_eq!(c.pruebas[1].exit_code, Some(0));
}

#[test]
fn codex_cadena_completa_exec_celda_wait_y_write_stdin() {
    let c = sesion_sintetica(&codex(), &[
        mensaje_codex(),
        exec_con_id("X", r#"await Promise.allSettled([
  tools.exec_command({cmd: "cargo test", yield_time_ms: 1000}),
  tools.exec_command({cmd: "git status"}),
]);"#),
        salida_con_id("X", json!([encabezado_de_celda("Script running with cell ID 17")])),
        llamada_wait("W", "17"),
        salida_de_funcion("W", json!([
            encabezado_de_celda("Script completed"),
            texto(&json!([
                cumplida(json!({"session_id": 36440, "output": "   Compiling ficticio v0.1.0\n"})),
                cumplida(json!({"exit_code": 0, "output": "On branch main"})),
            ]).to_string()),
        ])),
        mensaje_asistente("Sigue compilando; vuelvo a consultar."),
        exec_con_id("Y", r#"await Promise.allSettled([
  tools.write_stdin({session_id: 36440, chars: "", yield_time_ms: 1000}),
  tools.exec_command({cmd: "git log -1"}),
]);"#),
        salida_con_id("Y", json!([encabezado_de_celda("Script running with cell ID 18")])),
        llamada_wait("W2", "18"),
        salida_de_funcion("W2", json!([
            encabezado_de_celda("Script completed"),
            texto(&json!([
                cumplida(json!({"exit_code": 1, "output": "test result: FAILED. 0 passed; 1 failed\n"})),
                cumplida(json!({"exit_code": 0, "output": "commit ficticio"})),
            ]).to_string()),
        ])),
    ]);
    assert_eq!(c.pruebas.len(), 1);
    let prueba = &c.pruebas[0];
    assert_eq!(prueba.comando, "cargo test");
    assert_eq!(prueba.exit_code, Some(1));
    assert_eq!(prueba.n_mensaje, 1);
    assert!(prueba.extracto.contains("Compiling ficticio"));
    assert!(prueba.extracto.contains("FAILED. 0 passed; 1 failed"));
    assert!(!prueba.extracto.contains("commit ficticio"));
    assert!(!prueba.extracto.contains("On branch"));
}

#[test]
fn codex_wait_que_sigue_cediendo_conserva_la_espera() {
    let c = sesion_sintetica(&codex(), &[
        mensaje_codex(),
        exec_con_id("X", r#"text(await tools.exec_command({cmd: "pytest -q"}))"#),
        salida_con_id("X", json!([encabezado_de_celda("Script running with cell ID 4")])),
        llamada_wait("W1", "4"),
        salida_de_funcion("W1", json!([encabezado_de_celda("Script running with cell ID 4")])),
        llamada_wait("W2", "4"),
        salida_de_funcion("W2", json!([texto(&cumplida(json!({"exit_code": 0, "output": "3 passed"})).to_string())])),
    ]);
    assert_eq!(c.pruebas.len(), 1);
    assert_eq!((c.pruebas[0].extracto.as_str(), c.pruebas[0].exit_code), ("3 passed", Some(0)));
}

#[test]
fn codex_proceso_que_nunca_termina_se_emite_al_final_sin_exit_code() {
    let c = sesion_sintetica(&codex(), &[
        mensaje_codex(),
        exec_con_id("X", r#"text(await tools.exec_command({cmd: "cargo test", yield_time_ms: 1000}))"#),
        salida_con_id("X", json!([encabezado_de_celda("Script running with cell ID 3")])),
        llamada_wait("W", "3"),
        salida_de_funcion("W", json!([texto(&cumplida(json!({
            "session_id": 55, "output": "   Compiling ficticio v0.1.0\n"
        })).to_string())])),
        exec_con_id("Y", r#"text(await tools.write_stdin({session_id: 55, chars: "", yield_time_ms: 1000}))"#),
        salida_con_id("Y", json!([
            encabezado_de_celda("Script completed"),
            texto(&json!({"session_id": 55, "output": "running 1 test\n"}).to_string()),
        ])),
        mensaje_asistente("Todavía corre."),
    ]);
    assert_eq!(c.pruebas.len(), 1);
    assert_eq!(c.pruebas[0].comando, "cargo test");
    assert_eq!(c.pruebas[0].exit_code, None);
    assert_eq!(c.pruebas[0].n_mensaje, 1);
    assert!(c.pruebas[0].extracto.contains("Compiling ficticio"));
    assert!(c.pruebas[0].extracto.contains("running 1 test"));
}

#[test]
fn codex_write_stdin_a_un_proceso_desconocido_se_ignora() {
    let c = sesion_sintetica(&codex(), &[
        mensaje_codex(),
        exec_con_id("X", r#"text(await tools.exec_command({cmd: "cargo test"}))"#),
        salida_con_id("X", json!([texto(&json!({"session_id": 7, "output": "parcial"}).to_string())])),
        exec_con_id("Y", r#"text(await tools.write_stdin({session_id: 999, chars: ""}))"#),
        salida_con_id("Y", json!([texto(&json!({"exit_code": 0, "output": "ajeno"}).to_string())])),
    ]);
    assert_eq!(c.pruebas.len(), 1);
    assert_eq!((c.pruebas[0].extracto.as_str(), c.pruebas[0].exit_code), ("parcial", None));
}

#[test]
fn codex_prueba_sin_salida_se_emite_al_final() {
    let c = sesion_sintetica(&codex(), &[
        mensaje_codex(),
        exec_con_id("X", r#"text(await tools.exec_command({cmd: "pytest"}))"#),
    ]);
    assert_eq!(c.pruebas.len(), 1);
    assert_eq!(c.pruebas[0].comando, "pytest");
    assert_eq!((c.pruebas[0].extracto.as_str(), c.pruebas[0].exit_code), ("", None));
}

#[test]
fn codex_filtra_secretos_partidos_entre_trozos() {
    let (primero, segundo) = JWT.split_at(12);
    let c = sesion_sintetica(&codex(), &[
        mensaje_codex(),
        exec_con_id("X", r#"text(await tools.exec_command({cmd: "cargo test"}))"#),
        salida_con_id("X", json!([texto(&json!({"session_id": 8, "output": format!("token {primero}")}).to_string())])),
        exec_con_id("Y", r#"text(await tools.write_stdin({session_id: 8, chars: ""}))"#),
        salida_con_id("Y", json!([texto(&json!({"exit_code": 0, "output": format!("{segundo} fin")}).to_string())])),
    ]);
    assert_eq!(c.pruebas.len(), 1);
    assert!(!c.pruebas[0].extracto.contains(JWT));
    assert!(c.pruebas[0].extracto.contains("[secreto eliminado: jwt]"));
    assert_eq!(c.pruebas[0].exit_code, Some(0));
}

// --- Falla B: qué comando cuenta como prueba ---

fn patrones_de_comando() -> RegexSet {
    RegexSet::new(["pytest", "cargo test", "unittest", "npm test", "dotnet test", "Invoke-Pester"]).unwrap()
}

#[test]
fn es_prueba_segun_la_tabla() {
    let casos: &[(&str, bool)] = &[
        ("cargo test", true),
        ("cd /d/x && cargo test --test indice -- --nocapture 2>&1 | tail -5", true),
        (r#"R='D:\x' && export A=1 && cargo test 2>&1 | grep -E "^test result""#, true),
        ("& $py -m pytest -q tests/test_x.py", true),
        ("python -m unittest discover", true),
        ("timeout 600 npm test", true),
        ("Invoke-Pester -Path tests", true),
        ("Get-ChildItem -Recurse -Exclude .pytest_cache", false),
        ("Remove-Item -Recurse .pytest_cache", false),
        ("Select-String -Path log.txt -Pattern pytest", false),
        (r#"grep -rn "cargo test" docs/"#, false),
        (r#"git commit -m "fix: cargo test verde""#, false),
        ("echo cargo test", false),
        ("git commit -F - <<'EOF'\n- `cargo test` 62/62\nEOF", false),
        ("python -I - <<'EOF'\nif 'cargo test' in inp: print(1)\nEOF", false),
        ("cat <<EOF > a.txt\npytest\nEOF\ncargo test", true),
    ];
    let patrones = patrones_de_comando();
    let fallos: Vec<_> = casos
        .iter()
        .filter(|(comando, esperado)| es_prueba(comando, &patrones) != *esperado)
        .map(|(comando, esperado)| format!("{comando:?} debía ser {esperado}"))
        .collect();
    assert!(fallos.is_empty(), "{fallos:#?}");
}

#[test]
fn es_prueba_variantes_de_heredoc_y_prefijos() {
    let casos: &[(&str, bool)] = &[
        ("cat <<-FIN\n\tpytest\n\tFIN\n", false),
        ("cat <<\"FIN\"\r\ncargo test\r\nFIN\r\n", false),
        ("cat <<FIN\r\ncargo test\r\nFIN\r\npytest", true),
        ("$m = @'\ncargo test\n'@\ngit commit -m $m", false),
        ("$m = @\"\npytest\n\"@\npytest -q", true),
        ("time cargo test", true),
        ("env RUST_LOG=debug cargo test", true),
        ("RUST_LOG=debug CI=1 cargo test", true),
        ("timeout 30 cargo test", true),
        ("echo listo; cargo test", true),
        ("cat a.txt || pytest", true),
        ("(Get-Content log.txt) | Select-String pytest", false),
        ("Get-Content run.log | pytest -q", true),
        ("npm run build", false),
        ("", false),
    ];
    let patrones = patrones_de_comando();
    let fallos: Vec<_> = casos
        .iter()
        .filter(|(comando, esperado)| es_prueba(comando, &patrones) != *esperado)
        .map(|(comando, esperado)| format!("{comando:?} debía ser {esperado}"))
        .collect();
    assert!(fallos.is_empty(), "{fallos:#?}");
}

#[test]
fn codex_comando_de_lectura_con_pytest_cache_no_es_prueba() {
    let c = sesion_sintetica(&codex(), &[
        mensaje_codex(),
        exec_con_id("lectura-1", r#"text(await tools.exec_command({cmd: "Get-ChildItem -Recurse -Exclude .pytest_cache"}))
text(await tools.exec_command({cmd: "Remove-Item -Recurse .pytest_cache"}))"#),
        salida_con_id("lectura-1", json!([
            texto(&json!({"exit_code": 0, "output": "a.py"}).to_string()),
            texto(&json!({"exit_code": 0, "output": ""}).to_string()),
        ])),
        json!({"type": "response_item", "payload": {
            "type": "function_call", "name": "exec_command", "call_id": "lectura-2",
            "arguments": json!({"cmd": "Get-ChildItem .pytest_cache"}).to_string()
        }}),
        salida_de_funcion("lectura-2", json!("Chunk ID: 1\nOutput:\nCACHEDIR.TAG")),
        exec_con_id("real", r#"text(await tools.exec_command({cmd: "pytest -q"}))"#),
        salida_con_id("real", json!([texto(&json!({"exit_code": 0, "output": "1 passed"}).to_string())])),
    ]);
    assert_eq!(c.pruebas.len(), 1);
    assert_eq!(c.pruebas[0].comando, "pytest -q");
}

#[test]
fn claude_code_comando_de_lectura_con_pytest_cache_no_es_prueba() {
    let lector = LectorClaudeCode { raiz: PathBuf::new() };
    let uso = |id: &str, nombre: &str, comando: &str| json!({
        "type": "assistant", "isSidechain": false, "message": {"content": [
            {"type": "text", "text": "Reviso la caché."},
            {"type": "tool_use", "id": id, "name": nombre, "input": {"command": comando}}
        ]}
    });
    let resultado = |id: &str, salida: &str| json!({
        "type": "user", "isSidechain": false, "message": {"content": [
            {"type": "tool_result", "tool_use_id": id, "content": salida}
        ]}
    });
    let c = sesion_sintetica(&lector, &[
        uso("a", "PowerShell", "Get-ChildItem -Recurse -Exclude .pytest_cache"),
        resultado("a", "a.py"),
        uso("b", "PowerShell", "Remove-Item -Recurse .pytest_cache"),
        resultado("b", ""),
        uso("c", "Bash", "git commit -F - <<'EOF'\n- `cargo test` 62/62\nEOF"),
        resultado("c", "[main abc] cambio"),
        uso("d", "Bash", "cargo test"),
        resultado("d", "test result: ok. 62 passed"),
    ]);
    assert_eq!(c.pruebas.len(), 1);
    assert_eq!(c.pruebas[0].comando, "cargo test");
    assert!(c.pruebas[0].extracto.contains("62 passed"));
}

#[test]
fn codex_pendientes_se_emiten_en_el_orden_en_que_se_vieron() {
    let c = sesion_sintetica(&codex(), &[
        mensaje_codex(),
        exec_con_id("A", r#"text(await tools.exec_command({cmd: "cargo test --lib"}))"#),
        salida_con_id("A", json!([texto(&json!({"session_id": 30, "output": "a"}).to_string())])),
        mensaje_asistente("Segundo intento."),
        exec_con_id("B", r#"text(await tools.exec_command({cmd: "pytest -q"}))"#),
        exec_con_id("C", r#"text(await tools.exec_command({cmd: "cargo test --doc"}))"#),
        salida_con_id("C", json!([texto(&json!({"session_id": 10, "output": "c"}).to_string())])),
        exec_con_id("D", r#"text(await tools.exec_command({cmd: "pytest tests/b.py"}))"#),
        salida_con_id("D", json!([encabezado_de_celda("Script running with cell ID 2")])),
    ]);
    let comandos: Vec<_> = c.pruebas.iter().map(|p| (p.comando.as_str(), p.n_mensaje)).collect();
    assert_eq!(comandos, [
        ("cargo test --lib", 1),
        ("pytest -q", 2),
        ("cargo test --doc", 2),
        ("pytest tests/b.py", 2),
    ]);
    assert!(c.pruebas.iter().all(|p| p.exit_code.is_none()));
}

#[test]
fn codex_wait_acepta_cell_id_numerico_y_consulta_con_variable_no_rompe() {
    let c = sesion_sintetica(&codex(), &[
        mensaje_codex(),
        exec_con_id("X", r#"text(await tools.exec_command({cmd: "cargo test"}))"#),
        salida_con_id("X", json!([encabezado_de_celda("Script running with cell ID 9")])),
        json!({"type": "response_item", "payload": {
            "type": "function_call", "name": "wait", "call_id": "W",
            "arguments": json!({"cell_id": 9}).to_string()
        }}),
        salida_de_funcion("W", json!([texto(&json!({"session_id": 12, "output": "inicio\n"}).to_string())])),
        // El número de proceso no es un literal: la posición no se puede atribuir.
        exec_con_id("Y", r#"const sid = 12; text(await tools.write_stdin({session_id: sid}))"#),
        salida_con_id("Y", json!([texto(&json!({"exit_code": 0, "output": "fin\n"}).to_string())])),
    ]);
    assert_eq!(c.pruebas.len(), 1);
    assert_eq!((c.pruebas[0].extracto.as_str(), c.pruebas[0].exit_code), ("inicio", None));
}

// --- Ronda 3: formas de JS de `gpt-6-luna` ---

const ENCABEZADO_DE_SCRIPT: &str = "Script completed\nWall time 3.4 seconds\nOutput:\n";

fn rutas_editadas(c: &alejandria::conversaciones::Conversacion) -> Vec<&str> {
    c.ediciones.iter().map(|e| e.ruta.as_str()).collect()
}

#[test]
fn codex_parche_en_variable_con_update_file() {
    let c = sesion_sintetica(&codex(), &[
        mensaje_codex(),
        exec_codex(r#"const patch = "*** Begin Patch\n*** Update File: src/vigilante.rs\n@@\n-a\n+b\n*** End Patch";
text(await tools.apply_patch(patch));"#),
        salida_exec_codex(json!([texto(ENCABEZADO_DE_SCRIPT), texto("se aplicó el parche")])),
    ]);
    assert_eq!(rutas_editadas(&c), ["src/vigilante.rs"]);
    assert_eq!(c.ediciones[0].n_mensaje, 1);
    assert!(c.pruebas.is_empty());
}

#[test]
fn codex_parche_en_variable_con_add_file() {
    // Con comillas invertidas los saltos son reales, no la secuencia `\n`.
    let c = sesion_sintetica(&codex(), &[
        mensaje_codex(),
        exec_codex(r#"let parche = `*** Begin Patch
*** Add File: docs/nuevo.md
+# Nuevo
*** End Patch`;
text(await tools.apply_patch(parche));"#),
        salida_exec_codex(json!([texto(ENCABEZADO_DE_SCRIPT)])),
    ]);
    assert_eq!(rutas_editadas(&c), ["docs/nuevo.md"]);
}

#[test]
fn codex_parche_en_variable_acepta_var_y_comillas_simples() {
    let c = sesion_sintetica(&codex(), &[
        mensaje_codex(),
        exec_codex(r#"var p1 = '*** Begin Patch\n*** Update File: src/a.rs\n@@\n-a\n+b\n*** End Patch'
var p2 = "*** Begin Patch\n*** Delete File: src/b.rs\n*** End Patch"
text(await tools.apply_patch(p1)); text(await tools.apply_patch(p2))"#),
    ]);
    assert_eq!(rutas_editadas(&c), ["src/a.rs", "src/b.rs"]);
}

#[test]
fn codex_identificador_sin_asignacion_literal_se_ignora() {
    let c = sesion_sintetica(&codex(), &[
        mensaje_codex(),
        exec_codex(r#"text(await tools.apply_patch(desconocido));
text(await tools.apply_patch(tarde));
const tarde = "*** Update File: src/tarde.rs";
const ruta = "src/dinamica.rs";
const interpolado = `*** Update File: ${ruta}`;
const concatenado = "*** Update File: " + ruta;
const llamado = leerParche("*** Update File: src/otro.rs");
text(await tools.apply_patch(interpolado));
text(await tools.apply_patch(concatenado));
text(await tools.apply_patch(llamado));"#),
    ]);
    assert!(c.ediciones.is_empty(), "{:?}", rutas_editadas(&c));
}

#[test]
fn codex_variable_reasignada_usa_el_ultimo_literal_o_se_descarta() {
    let c = sesion_sintetica(&codex(), &[
        mensaje_codex(),
        exec_codex(r#"let a = "*** Update File: src/a1.rs";
a = "*** Update File: src/a2.rs";
text(await tools.apply_patch(a));
let b = "*** Update File: src/b1.rs";
b = "*** Update File: " + algo;
text(await tools.apply_patch(b));
let c = "*** Update File: src/c1.rs";
c += "\n*** Update File: src/c2.rs";
text(await tools.apply_patch(c));"#),
    ]);
    assert_eq!(rutas_editadas(&c), ["src/a2.rs"]);
}

#[test]
fn codex_cmd_en_variable() {
    let c = sesion_sintetica(&codex(), &[
        mensaje_codex(),
        exec_codex(r#"const orden = "cargo test --test proyectos";
const r = await tools.exec_command({ cmd: orden, workdir: "D:\\x", yield_time_ms: 30000 });
text(JSON.stringify(r));"#),
        salida_exec_codex(json!([
            texto(ENCABEZADO_DE_SCRIPT),
            texto(&json!({"exit_code": 1, "output": "error[E0432]: ficticio"}).to_string()),
        ])),
    ]);
    assert_eq!(c.pruebas.len(), 1);
    assert_eq!(c.pruebas[0].comando, "cargo test --test proyectos");
    assert_eq!((c.pruebas[0].extracto.as_str(), c.pruebas[0].exit_code), ("error[E0432]: ficticio", Some(1)));
}

#[test]
fn codex_cmd_abreviado_equivale_a_cmd_dos_puntos_cmd() {
    let c = sesion_sintetica(&codex(), &[
        mensaje_codex(),
        exec_codex(r#"const cmd = "cargo test --lib";
await tools.exec_command({cmd});
await tools.exec_command({ workdir: "D:\\x", cmd, yield_time_ms: 1000 });
await tools.exec_command({ cmd: "git status" });"#),
        salida_exec_codex(json!([
            texto(ENCABEZADO_DE_SCRIPT),
            texto(&json!({"exit_code": 0, "output": "uno"}).to_string()),
            texto(&json!({"exit_code": 1, "output": "dos"}).to_string()),
            texto(&json!({"exit_code": 0, "output": "tres"}).to_string()),
        ])),
    ]);
    let vistas: Vec<_> = c
        .pruebas
        .iter()
        .map(|p| (p.comando.as_str(), p.extracto.as_str(), p.exit_code))
        .collect();
    assert_eq!(vistas, [("cargo test --lib", "uno", Some(0)), ("cargo test --lib", "dos", Some(1))]);
}

#[test]
fn codex_cmd_variable_sin_literal_no_genera_comando() {
    let c = sesion_sintetica(&codex(), &[
        mensaje_codex(),
        exec_codex(r#"const base = "cargo test";
const cmd = base + " --lib";
await tools.exec_command({cmd});
await tools.exec_command({ cmd: desconocida });
await tools.exec_command({ cmd: `${base} --doc` });"#),
        salida_exec_codex(json!([texto(ENCABEZADO_DE_SCRIPT)])),
    ]);
    assert!(c.pruebas.is_empty());
}

#[test]
fn codex_salida_en_texto_plano_con_exit_code_aparte() {
    let c = sesion_sintetica(&codex(), &[
        mensaje_codex(),
        exec_codex(r#"const r = await tools.exec_command({ cmd: "cargo test --test proyectos --test vigilante", workdir: "D:\\x", yield_time_ms: 30000 });
text(r.output); text(`exit_code=${r.exit_code}`);"#),
        salida_exec_codex(json!([
            texto(ENCABEZADO_DE_SCRIPT),
            texto("   Compiling alejandria v0.1.0\nerror[E0432]: unresolved import"),
            texto("exit_code=1"),
        ])),
    ]);
    assert_eq!(c.pruebas.len(), 1);
    assert_eq!(c.pruebas[0].exit_code, Some(1));
    assert_eq!(
        c.pruebas[0].extracto,
        "   Compiling alejandria v0.1.0\nerror[E0432]: unresolved import"
    );
}

#[test]
fn codex_exit_code_en_texto_plano_acepta_dos_puntos_y_solo_una_linea_completa() {
    let con_salida = |fragmentos: &[&str]| {
        let mut salida = vec![texto(ENCABEZADO_DE_SCRIPT)];
        salida.extend(fragmentos.iter().map(|f| texto(f)));
        sesion_sintetica(&codex(), &[
            mensaje_codex(),
            exec_codex(r#"const r = await tools.exec_command({ cmd: "pytest -q" });
text(r.output); text(`exit_code: ${r.exit_code}`);"#),
            salida_exec_codex(Value::Array(salida)),
        ])
    };
    // Un `exit_code=7` dentro de una línea de la salida no es el código de la llamada.
    let c = con_salida(&["la salida cita exit_code=7 a medias\nfin", "  exit_code : 0  "]);
    assert_eq!(c.pruebas[0].exit_code, Some(0));
    assert_eq!(c.pruebas[0].extracto, "la salida cita exit_code=7 a medias\nfin");
    // Sin línea de código, el encabezado igual se quita y no hay código.
    let c = con_salida(&["salida sin código\nexit_code=undefined"]);
    assert_eq!(c.pruebas[0].exit_code, None);
    assert_eq!(c.pruebas[0].extracto, "salida sin código\nexit_code=undefined");
    // Un código negativo también cuenta.
    let c = con_salida(&["abortado", "exit_code=-1"]);
    assert_eq!((c.pruebas[0].extracto.as_str(), c.pruebas[0].exit_code), ("abortado", Some(-1)));
}

#[test]
fn codex_json_con_etiqueta_es_salida_estructurada() {
    let focused = json!({
        "chunk_id": "480111", "wall_time_seconds": 2.4, "exit_code": 1,
        "original_token_count": 260, "output": "   Compiling alejandria\nerror[E0432]: ficticio"
    });
    let c = sesion_sintetica(&codex(), &[
        mensaje_codex(),
        exec_codex(r#"const focused = await tools.exec_command({ cmd: "cargo test --test proyectos --test vigilante", workdir: "D:\\x", yield_time_ms: 30000 });
text(`FOCUSED ${JSON.stringify(focused)}`);"#),
        salida_exec_codex(json!([
            texto(ENCABEZADO_DE_SCRIPT),
            texto(&format!("FOCUSED {focused}")),
        ])),
    ]);
    assert_eq!(c.pruebas.len(), 1);
    assert_eq!(c.pruebas[0].exit_code, Some(1));
    assert_eq!(c.pruebas[0].extracto, "   Compiling alejandria\nerror[E0432]: ficticio");
}

#[test]
fn codex_json_con_etiqueta_acepta_dos_puntos_y_rechaza_etiquetas_largas() {
    let payload = json!({"exit_code": 3, "session_id": null, "output": "salida"}).to_string();
    let con_fragmento = |fragmento: String| {
        sesion_sintetica(&codex(), &[
            mensaje_codex(),
            exec_codex(r#"text(await tools.exec_command({ cmd: "pytest -q" }))"#),
            salida_exec_codex(json!([texto(ENCABEZADO_DE_SCRIPT), texto(&fragmento)])),
        ])
    };
    let c = con_fragmento(format!("RESULTADO-1:   {payload}"));
    assert_eq!((c.pruebas[0].extracto.as_str(), c.pruebas[0].exit_code), ("salida", Some(3)));
    // Una etiqueta de más de 31 caracteres ya no es una etiqueta: es texto plano.
    let largo = format!("{} {payload}", "E".repeat(32));
    let c = con_fragmento(largo.clone());
    assert_eq!((c.pruebas[0].extracto.as_str(), c.pruebas[0].exit_code), (largo.as_str(), None));
    // Basura tras el JSON tampoco es una salida estructurada.
    let c = con_fragmento(format!("FOCUSED {payload} y más"));
    assert_eq!(c.pruebas[0].exit_code, None);
}

#[test]
fn codex_salida_anticipada_asigna_las_salidas_a_los_primeros_comandos() {
    let focused = json!({
        "chunk_id": "480111", "wall_time_seconds": 2.4, "exit_code": 1,
        "original_token_count": 260, "output": "error[E0432]: unresolved import"
    });
    let c = sesion_sintetica(&codex(), &[
        mensaje_codex(),
        exec_codex(r#"const focused = await tools.exec_command({ cmd: "cargo test --test proyectos --test vigilante", workdir: "D:\\x", yield_time_ms: 30000 });
text(`FOCUSED ${JSON.stringify(focused)}`);
if (focused.exit_code !== 0) exit();
const full = await tools.exec_command({ cmd: "cargo test 2>&1 | Select-String 'test result:'; Write-Output fin", workdir: "D:\\x" });
text(`FULL ${JSON.stringify(full)}`);
if (full.exit_code !== 0) exit();
const build = await tools.exec_command({ cmd: "cargo build", workdir: "D:\\x" });
text(`BUILD ${JSON.stringify(build)}`);"#),
        salida_exec_codex(json!([
            texto(ENCABEZADO_DE_SCRIPT),
            texto(&format!("FOCUSED {focused}")),
        ])),
    ]);
    // El segundo comando es una prueba, pero no corrió: no se emite ni ahora ni al cerrar.
    assert_eq!(c.pruebas.len(), 1);
    assert_eq!(c.pruebas[0].comando, "cargo test --test proyectos --test vigilante");
    assert_eq!(c.pruebas[0].exit_code, Some(1));
    assert_eq!(c.pruebas[0].extracto, "error[E0432]: unresolved import");
    assert_eq!(c.pruebas[0].n_mensaje, 1);
}

#[test]
fn codex_salida_anticipada_con_comentario_de_promise_all_sigue_la_regla_nueva() {
    let c = sesion_sintetica(&codex(), &[
        mensaje_codex(),
        exec_codex(r#"// no usar Promise.all aquí: cada paso depende del anterior
const a = await tools.exec_command({ cmd: "pytest -q" });
text(`A ${JSON.stringify(a)}`);
if (a.exit_code !== 0) exit();
const b = await tools.exec_command({ cmd: "Write-Output 'Promise.allSettled'" });
await tools.exec_command({ cmd: "cargo test" });"#),
        salida_exec_codex(json!([
            texto(ENCABEZADO_DE_SCRIPT),
            texto(&format!("A {}", json!({"exit_code": 2, "output": "falló"}))),
        ])),
    ]);
    assert_eq!(c.pruebas.len(), 1);
    assert_eq!(c.pruebas[0].comando, "pytest -q");
    assert_eq!((c.pruebas[0].extracto.as_str(), c.pruebas[0].exit_code), ("falló", Some(2)));
}

#[test]
fn codex_all_settled_con_dos_comandos_y_dos_salidas_sigue_igual() {
    let c = sesion_sintetica(&codex(), &[
        mensaje_codex(),
        exec_codex(r#"const [a, b] = await Promise.allSettled([
  tools.exec_command({ cmd: "cargo test --lib" }),
  tools.exec_command({ cmd: "pytest -q" }),
]);
text(JSON.stringify(a)); text(JSON.stringify(b));"#),
        salida_exec_codex(json!([
            texto(ENCABEZADO_DE_SCRIPT),
            texto(&cumplida(json!({"exit_code": 0, "output": "bien"})).to_string()),
            texto(&cumplida(json!({"exit_code": 1, "output": "mal"})).to_string()),
        ])),
    ]);
    let vistas: Vec<_> = c
        .pruebas
        .iter()
        .map(|p| (p.comando.as_str(), p.extracto.as_str(), p.exit_code))
        .collect();
    assert_eq!(vistas, [("cargo test --lib", "bien", Some(0)), ("pytest -q", "mal", Some(1))]);
}

#[test]
fn codex_promesas_en_paralelo_con_menos_salidas_siguen_la_regla_estricta() {
    for combinador in ["all", "allSettled"] {
        let js = format!(
            r#"await Promise.{combinador}([
  tools.exec_command({{ cmd: "cargo test --lib" }}),
  tools.exec_command({{ cmd: "pytest -q" }}),
]);"#
        );
        let c = sesion_sintetica(&codex(), &[
            mensaje_codex(),
            exec_codex(&js),
            salida_exec_codex(json!([
                texto(ENCABEZADO_DE_SCRIPT),
                texto(&cumplida(json!({"exit_code": 0, "output": "no se sabe de quién"})).to_string()),
            ])),
        ]);
        // Sin certeza de quién produjo cada salida, ninguna se atribuye.
        assert_eq!(c.pruebas.len(), 2, "{combinador}");
        assert!(c.pruebas.iter().all(|p| p.extracto.is_empty() && p.exit_code.is_none()), "{combinador}");
    }
}

#[test]
fn codex_salida_anticipada_conserva_el_proceso_que_sigue_corriendo() {
    // El primer comando cedió con `session_id`; el segundo no corrió. La consulta posterior cierra el primero.
    let c = sesion_sintetica(&codex(), &[
        mensaje_codex(),
        exec_con_id("X", r#"const a = await tools.exec_command({ cmd: "cargo test", yield_time_ms: 1000 });
text(`A ${JSON.stringify(a)}`);
if (a.exit_code !== 0) exit();
await tools.exec_command({ cmd: "pytest -q" });"#),
        salida_con_id("X", json!([
            texto(ENCABEZADO_DE_SCRIPT),
            texto(&format!("A {}", json!({"session_id": 77, "output": "   Compiling ficticio\n"}))),
        ])),
        exec_con_id("Y", r#"text(await tools.write_stdin({session_id: 77, chars: ""}))"#),
        salida_con_id("Y", json!([texto(&json!({"exit_code": 0, "output": "test result: ok"}).to_string())])),
    ]);
    assert_eq!(c.pruebas.len(), 1);
    assert_eq!(c.pruebas[0].comando, "cargo test");
    assert_eq!(c.pruebas[0].exit_code, Some(0));
    assert!(c.pruebas[0].extracto.contains("Compiling ficticio"));
    assert!(c.pruebas[0].extracto.contains("test result: ok"));
}

fn comprimir(datos: &[u8]) -> Vec<u8> {
    compress_to_vec(datos, CompressionLevel::Fastest)
}

/// Copia de `codex_min.jsonl` con el `cwd` del `session_meta` reemplazado.
fn sesion_codex_con_cwd(cwd: &str) -> String {
    let contenido = fs::read_to_string(fixture("codex_min.jsonl")).unwrap();
    let mut lineas: Vec<String> = contenido.lines().map(str::to_owned).collect();
    let mut primera: Value = serde_json::from_str(&lineas[0]).unwrap();
    primera["payload"]["cwd"] = Value::String(cwd.to_owned());
    lineas[0] = primera.to_string();
    lineas.join("\n") + "\n"
}

/// Escribe una sesión de Codex (comprimida si el nombre termina en `.zst`) con el `cwd` dado y
/// la fecha de modificación de hace `dias` días.
fn escribir_sesion_codex(ruta: &Path, cwd: &str, dias: u64) {
    fs::create_dir_all(ruta.parent().unwrap()).unwrap();
    let texto = sesion_codex_con_cwd(cwd);
    let bytes = if ruta.extension().is_some_and(|extension| extension == "zst") {
        comprimir(texto.as_bytes())
    } else {
        texto.into_bytes()
    };
    fs::write(ruta, bytes).unwrap();
    let fecha = SystemTime::now() - Duration::from_secs(dias * 86_400);
    fs::File::options()
        .write(true)
        .open(ruta)
        .unwrap()
        .set_modified(fecha)
        .unwrap();
}

#[test]
fn codex_lee_sesiones_comprimidas() {
    let dir = tempfile::tempdir().unwrap();
    let plano = dir.path().join("a/rollout-x.jsonl");
    fs::create_dir_all(plano.parent().unwrap()).unwrap();
    fs::copy(fixture("codex_min.jsonl"), &plano).unwrap();
    let datos = fs::read(&plano).unwrap();
    let comprimido = dir.path().join("b/rollout-x.jsonl.zst");
    fs::create_dir_all(comprimido.parent().unwrap()).unwrap();
    fs::write(&comprimido, comprimir(&datos)).unwrap();

    let en_plano = codex().leer(&plano, &patrones()).unwrap().unwrap();
    let en_zst = codex().leer(&comprimido, &patrones()).unwrap().unwrap();

    assert_eq!(en_zst.sesion, en_plano.sesion);
    assert_eq!(en_zst.cwd, en_plano.cwd);
    assert_eq!(en_zst.mensajes, en_plano.mensajes);
    assert_eq!(en_zst.ediciones, en_plano.ediciones);
    assert_eq!(en_zst.pruebas, en_plano.pruebas);
    assert!(!en_zst.mensajes.is_empty());
    assert!(!en_zst.ediciones.is_empty());
    assert!(!en_zst.pruebas.is_empty());
}

#[test]
fn codex_sesion_comprimida_sin_id_toma_el_nombre_sin_extensiones() {
    let dir = tempfile::tempdir().unwrap();
    let ruta = dir.path().join("rollout-sin-id.jsonl.zst");
    let lineas = [
        json!({"type": "session_meta", "payload": {"cwd": "D:/Trabajo/demo"}}),
        json!({
            "timestamp": "2026-12-05T10:00:03Z", "type": "response_item", "payload": {
                "type": "message", "role": "user",
                "content": [{"type": "input_text", "text": "Hola"}]
            }
        }),
    ];
    let texto: String = lineas.iter().map(|linea| format!("{linea}\n")).collect();
    fs::write(&ruta, comprimir(texto.as_bytes())).unwrap();

    let conversacion = codex().leer(&ruta, &patrones()).unwrap().unwrap();

    assert_eq!(conversacion.sesion, "rollout-sin-id");
}

#[test]
fn codex_lee_zst_con_varios_marcos() {
    let dir = tempfile::tempdir().unwrap();
    let texto = fs::read_to_string(fixture("codex_min.jsonl")).unwrap();
    let plano = dir.path().join("rollout-x.jsonl");
    fs::write(&plano, &texto).unwrap();
    // El corte queda entre el mensaje del usuario y el del asistente: un solo marco da la mitad.
    let lineas: Vec<&str> = texto.split_inclusive('\n').collect();
    let (primera, segunda) = lineas.split_at(4);
    let mut bytes = comprimir(primera.concat().as_bytes());
    bytes.extend(comprimir(segunda.concat().as_bytes()));
    let comprimido = dir.path().join("rollout-x.jsonl.zst");
    fs::write(&comprimido, bytes).unwrap();

    let en_plano = codex().leer(&plano, &patrones()).unwrap().unwrap();
    let en_zst = codex().leer(&comprimido, &patrones()).unwrap().unwrap();

    assert_eq!(en_plano.mensajes.len(), 2);
    assert_eq!(en_zst.mensajes.len(), en_plano.mensajes.len());
    assert_eq!(en_zst.pruebas, en_plano.pruebas);
}

#[test]
fn codex_zst_corrupto_se_salta() {
    let dir = tempfile::tempdir().unwrap();
    let raiz = dir.path().join("sessions");
    let roto = raiz.join("2026/10/05/rollout-roto.jsonl.zst");
    fs::create_dir_all(roto.parent().unwrap()).unwrap();
    fs::write(&roto, b"no es zstd").unwrap();
    let valido = raiz.join("2026/10/05/rollout-valido.jsonl.zst");
    escribir_sesion_codex(&valido, "D:/Trabajo/demo", 0);
    let lector = LectorCodex { raiz, archivadas: None, dias: 3 };

    let candidatos = lector.candidatos_historicos(&["D:/Trabajo/demo".to_owned()]).unwrap();

    assert_eq!(candidatos, [valido]);
    assert!(lector.leer(&roto, &patrones()).is_err());
}

#[test]
fn codex_zst_truncado_o_con_basura_al_final_es_error() {
    let dir = tempfile::tempdir().unwrap();
    let datos = fs::read(fixture("codex_min.jsonl")).unwrap();
    let completo = comprimir(&datos);

    // Un EOF a mitad de un marco no es el borde de un marco.
    let truncado = dir.path().join("rollout-truncado.jsonl.zst");
    fs::write(&truncado, &completo[..completo.len() - 6]).unwrap();
    assert!(codex().leer(&truncado, &patrones()).is_err());

    // Lo que sigue a un marco completo debe ser otro marco, no bytes sueltos.
    let con_basura = dir.path().join("rollout-basura.jsonl.zst");
    let mut bytes = completo;
    bytes.extend_from_slice(b"basura");
    fs::write(&con_basura, bytes).unwrap();
    assert!(codex().leer(&con_basura, &patrones()).is_err());
}

#[test]
fn codex_candidatos_incluyen_archivadas_y_reanudadas() {
    let dir = tempfile::tempdir().unwrap();
    let raiz = dir.path().join("sessions");
    let archivadas = dir.path().join("archived_sessions");
    let reanudada = raiz.join("2026/01/02/rollout-reanudada.jsonl");
    escribir_sesion_codex(&reanudada, r"D:\Trabajo\demo\src", 0);
    let archivada = archivadas.join("rollout-archivada.jsonl.zst");
    escribir_sesion_codex(&archivada, "D:/Trabajo/demo", 0);
    escribir_sesion_codex(&raiz.join("2026/01/02/rollout-ajena.jsonl"), "C:/otro", 0);
    let antigua = raiz.join("2026/01/03/rollout-antigua.jsonl");
    escribir_sesion_codex(&antigua, "D:/Trabajo/demo", 30);
    let lector = LectorCodex { raiz, archivadas: Some(archivadas), dias: 3 };
    let ubicaciones = ["D:/Trabajo/demo".to_owned()];

    let mut vivos = vec![reanudada.clone(), archivada.clone()];
    vivos.sort();
    assert_eq!(lector.candidatos(&ubicaciones).unwrap(), vivos);

    let mut historicos = vec![reanudada, archivada, antigua];
    historicos.sort();
    assert_eq!(lector.candidatos_historicos(&ubicaciones).unwrap(), historicos);
}

const CANARIO: &str = "ghp_CANARIOabcdefghijklmnopqrstuvwxyz0123";

/// Base de OpenCode de prueba con las tablas y columnas que usa el lector, más una tabla
/// `credential` que el lector nunca debe tocar. Queda en modo WAL con la conexión escritora
/// abierta, así que `-wal` y `-shm` existen junto a la base.
struct BaseOpenCode {
    ruta: PathBuf,
    conexion: Connection,
}

impl BaseOpenCode {
    fn nueva(carpeta: &Path) -> Self {
        let ruta = carpeta.join("opencode.db");
        let conexion = Connection::open(&ruta).unwrap();
        conexion
            .execute_batch(
                "PRAGMA journal_mode=WAL;
                 CREATE TABLE session (id TEXT PRIMARY KEY, parent_id TEXT, directory TEXT NOT NULL,
                     title TEXT, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL);
                 CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL,
                     time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL);
                 CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT NOT NULL,
                     session_id TEXT NOT NULL, time_created INTEGER NOT NULL,
                     time_updated INTEGER NOT NULL, data TEXT NOT NULL);
                 CREATE TABLE credential (id TEXT PRIMARY KEY, data TEXT NOT NULL);",
            )
            .unwrap();
        conexion
            .execute("INSERT INTO credential (id, data) VALUES ('c1', ?1)", [CANARIO])
            .unwrap();
        Self { ruta, conexion }
    }

    fn candidato(&self, sesion: &str) -> PathBuf {
        PathBuf::from(format!("{}#{sesion}", self.ruta.display()))
    }

    fn sesion(&self, id: &str, directorio: &str, creada: i64, actualizada: i64) {
        self.conexion
            .execute(
                "INSERT INTO session (id, parent_id, directory, title, time_created, time_updated)
                 VALUES (?1, NULL, ?2, 'Sesión de prueba', ?3, ?4)",
                rusqlite::params![id, directorio, creada, actualizada],
            )
            .unwrap();
    }

    fn mensaje(&self, id: &str, sesion: &str, creado: i64, data: Value) {
        self.conexion
            .execute(
                "INSERT INTO message (id, session_id, time_created, time_updated, data)
                 VALUES (?1, ?2, ?3, ?3, ?4)",
                rusqlite::params![id, sesion, creado, data.to_string()],
            )
            .unwrap();
    }

    fn parte(&self, id: &str, mensaje: &str, sesion: &str, creada: i64, data: Value) {
        self.conexion
            .execute(
                "INSERT INTO part (id, message_id, session_id, time_created, time_updated, data)
                 VALUES (?1, ?2, ?3, ?4, ?4, ?5)",
                rusqlite::params![id, mensaje, sesion, creada, data.to_string()],
            )
            .unwrap();
    }

    /// Pasa lo escrito a la base principal: el lector la abre con `immutable=1` y no ve el WAL.
    fn consolidar(&self) {
        self.conexion
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
            .unwrap();
    }
}

fn mensaje_de_asistente(modelo: &str, entrada: u64, salida: u64) -> Value {
    json!({
        "role": "assistant",
        "modelID": modelo,
        "providerID": "demo",
        "tokens": {"input": entrada, "output": salida},
    })
}

fn parte_de_texto(texto: &str) -> Value {
    json!({"type": "text", "text": texto})
}

/// Una sesión de `D:/demo` con un mensaje del usuario y uno del asistente con texto.
fn sesion_sencilla(base: &BaseOpenCode, id: &str, actualizada: i64) {
    base.sesion(id, "D:/demo", 1_000, actualizada);
    base.mensaje("msg_1", id, 1_100, json!({"role": "user"}));
    base.parte("prt_1", "msg_1", id, 1_100, parte_de_texto("Hola."));
    base.mensaje("msg_2", id, 2_000, mensaje_de_asistente("modelo-demo", 10, 5));
    base.parte("prt_2", "msg_2", id, 2_000, parte_de_texto("Hola, ¿en qué ayudo?"));
}

/// Nombre, tamaño y fecha de modificación de cada archivo de la carpeta.
fn instantanea(carpeta: &Path) -> BTreeMap<String, (u64, SystemTime)> {
    fs::read_dir(carpeta)
        .unwrap()
        .map(|entrada| {
            let entrada = entrada.unwrap();
            let metadata = entrada.metadata().unwrap();
            let nombre = entrada.file_name().to_string_lossy().into_owned();
            (nombre, (metadata.len(), metadata.modified().unwrap()))
        })
        .collect()
}

#[test]
fn opencode_lee_sesion_con_mensajes_ediciones_y_pruebas() {
    let dir = tempfile::tempdir().unwrap();
    let base = BaseOpenCode::nueva(dir.path());
    base.sesion("ses_1", "D:/demo", 1_000, 9_000);
    base.mensaje("msg_1", "ses_1", 1_100, json!({"role": "user"}));
    base.parte("prt_1", "msg_1", "ses_1", 1_100, parte_de_texto("Arregla la prueba del módulo."));
    // Al mencionar un archivo con @, OpenCode guarda dos partes de texto sintéticas junto a la
    // parte `file`: la llamada a `read` y la salida de `read`, que es el contenido del archivo.
    base.parte(
        "prt_1b",
        "msg_1",
        "ses_1",
        1_101,
        json!({"type": "text", "synthetic": true,
            "text": "Called the Read tool with the following input: LLAMADA-SINTETICA"}),
    );
    base.parte(
        "prt_1c",
        "msg_1",
        "ses_1",
        1_102,
        json!({"type": "text", "synthetic": true, "text": "CONTENIDO-SINTETICO"}),
    );
    base.mensaje("msg_2", "ses_1", 2_000, mensaje_de_asistente("modelo-previo", 100, 20));
    base.parte(
        "prt_2",
        "msg_2",
        "ses_1",
        2_001,
        json!({"type": "reasoning", "text": "razonamiento-oculto"}),
    );
    base.parte("prt_3", "msg_2", "ses_1", 2_002, parte_de_texto("Voy a editar los archivos."));
    base.parte(
        "prt_4",
        "msg_2",
        "ses_1",
        2_003,
        json!({"type": "tool", "tool": "bash", "callID": "c1", "state": {
            "status": "completed",
            "input": {"command": "cargo test", "workdir": "D:/demo"},
            "output": "salida-de-cargo",
            "metadata": {"exit": 0, "output": "test result: ok. 3 passed"},
        }}),
    );
    base.parte(
        "prt_5",
        "msg_2",
        "ses_1",
        2_004,
        json!({"type": "tool", "tool": "edit", "callID": "c2", "state": {
            "input": {"filePath": "D:/demo/src/a.rs", "oldString": "x", "newString": "y"},
        }}),
    );
    base.parte(
        "prt_6",
        "msg_2",
        "ses_1",
        2_005,
        json!({"type": "tool", "tool": "write", "callID": "c3", "state": {
            "input": {"filePath": "D:/demo/src/b.rs", "content": "contenido-escrito"},
        }}),
    );
    base.parte(
        "prt_7",
        "msg_2",
        "ses_1",
        2_006,
        json!({"type": "tool", "tool": "read", "callID": "c4", "state": {
            "input": {"filePath": "D:/demo/README.md"},
            "output": "SALIDA-DE-LECTURA",
        }}),
    );
    base.parte(
        "prt_8",
        "msg_2",
        "ses_1",
        2_007,
        json!({"type": "patch", "files": ["D:/demo/src/c.rs"]}),
    );
    base.parte(
        "prt_9",
        "msg_2",
        "ses_1",
        2_008,
        json!({"type": "tool", "tool": "bash", "callID": "c5", "state": {
            "input": {"command": "git status"},
            "output": "SALIDA-DE-GIT",
            "metadata": {"exit": 0, "output": "SALIDA-DE-GIT"},
        }}),
    );
    base.mensaje("msg_3", "ses_1", 3_000, mensaje_de_asistente("modelo-demo", 50, 30));
    base.parte("prt_10", "msg_3", "ses_1", 3_001, parte_de_texto("Listo."));
    base.parte(
        "prt_11",
        "msg_3",
        "ses_1",
        3_002,
        json!({"type": "tool", "tool": "bash", "callID": "c6", "state": {
            "input": {"command": "pytest -q"},
            "output": "2 passed in 0.1s",
        }}),
    );
    base.consolidar();
    let lector = LectorOpenCode { base: base.ruta.clone() };

    let candidatos = lector.candidatos(&["D:/demo".to_owned()]).unwrap();
    assert_eq!(candidatos, [base.candidato("ses_1")]);
    let c = lector.leer(&candidatos[0], &patrones()).unwrap().unwrap();

    assert_eq!(lector.herramienta(), "opencode");
    assert_eq!(c.herramienta, "opencode");
    assert_eq!(c.sesion, "ses_1");
    assert_eq!(c.cwd, "D:/demo");
    assert_eq!(c.rama, None);
    assert_eq!(c.modelo.as_deref(), Some("modelo-demo"));
    assert_eq!((c.inicio.timestamp_millis(), c.fin.timestamp_millis()), (1_000, 9_000));
    assert_eq!(c.tokens, Some(Tokens { entrada: 150, salida: 50 }));

    let textos: Vec<_> = c.mensajes.iter().map(|m| (m.n, m.rol, m.texto.as_str())).collect();
    assert_eq!(
        textos,
        [
            (1, Rol::Usuario, "Arregla la prueba del módulo."),
            (2, Rol::Asistente, "Voy a editar los archivos."),
            (3, Rol::Asistente, "Listo."),
        ]
    );
    assert_eq!(c.mensajes[1].fecha.timestamp_millis(), 2_000);

    let ediciones: Vec<_> = c.ediciones.iter().map(|e| (e.ruta.as_str(), e.n_mensaje)).collect();
    assert_eq!(
        ediciones,
        [("D:/demo/src/a.rs", 2), ("D:/demo/src/b.rs", 2), ("D:/demo/src/c.rs", 2)]
    );

    // Solo los comandos de prueba quedan, con su salida: `git status` y `read` no.
    assert_eq!(c.pruebas.len(), 2, "{:?}", c.pruebas);
    assert_eq!(c.pruebas[0].comando, "cargo test");
    assert_eq!(c.pruebas[0].exit_code, Some(0));
    assert_eq!(c.pruebas[0].n_mensaje, 2);
    assert!(c.pruebas[0].extracto.contains("3 passed"));
    // Sin `metadata`, la salida sale de `state.output` y no hay código de salida.
    assert_eq!(c.pruebas[1].comando, "pytest -q");
    assert_eq!(c.pruebas[1].exit_code, None);
    assert_eq!(c.pruebas[1].n_mensaje, 3);
    assert!(c.pruebas[1].extracto.contains("2 passed"));

    let volcado = format!("{c:?}");
    for prohibido in [
        "razonamiento-oculto",
        "SALIDA-DE-LECTURA",
        "SALIDA-DE-GIT",
        "LLAMADA-SINTETICA",
        "CONTENIDO-SINTETICO",
        CANARIO,
    ] {
        assert!(!volcado.contains(prohibido), "se coló {prohibido}");
    }
}

#[test]
fn opencode_no_escribe_en_la_carpeta_de_la_base() {
    let dir = tempfile::tempdir().unwrap();
    let base = BaseOpenCode::nueva(dir.path());
    sesion_sencilla(&base, "ses_1", 5_000);
    base.consolidar();
    let lector = LectorOpenCode { base: base.ruta.clone() };

    let antes = instantanea(dir.path());
    assert!(antes.contains_key("opencode.db-wal"), "{antes:?}");
    assert!(antes.contains_key("opencode.db-shm"), "{antes:?}");

    let candidatos = lector.candidatos(&["D:/demo".to_owned()]).unwrap();
    assert_eq!(candidatos, [base.candidato("ses_1")]);
    assert!(lector.firma(&candidatos[0]).unwrap().is_some());
    let c = lector.leer(&candidatos[0], &patrones()).unwrap().unwrap();
    assert_eq!(c.mensajes.len(), 2);

    assert_eq!(instantanea(dir.path()), antes);
}

#[test]
fn opencode_solo_ofrece_sesiones_de_las_ubicaciones() {
    let dir = tempfile::tempdir().unwrap();
    let base = BaseOpenCode::nueva(dir.path());
    base.sesion("ses_a", "D:/demo", 1_000, 2_000);
    base.sesion("ses_b", r"D:\demo\sub", 1_000, 2_000);
    base.sesion("ses_c", "D:/otro", 1_000, 2_000);
    // Un nombre que empieza igual no es una subcarpeta.
    base.sesion("ses_d", "D:/demo-otro", 1_000, 2_000);
    base.consolidar();
    let lector = LectorOpenCode { base: base.ruta.clone() };

    let candidatos = lector.candidatos(&["D:/demo".to_owned()]).unwrap();

    assert_eq!(candidatos, [base.candidato("ses_a"), base.candidato("ses_b")]);
    assert_eq!(lector.candidatos_historicos(&["D:/demo".to_owned()]).unwrap(), candidatos);
    let sin_base = LectorOpenCode { base: dir.path().join("no-existe.db") };
    assert!(sin_base.candidatos(&["D:/demo".to_owned()]).unwrap().is_empty());
}

#[test]
fn opencode_firma_cambia_con_partes_nuevas() {
    let dir = tempfile::tempdir().unwrap();
    let base = BaseOpenCode::nueva(dir.path());
    sesion_sencilla(&base, "ses_1", 5_000);
    base.consolidar();
    let lector = LectorOpenCode { base: base.ruta.clone() };
    let candidato = base.candidato("ses_1");

    let antes = lector.firma(&candidato).unwrap().unwrap();
    assert_eq!(antes, (5_000, 2));

    // Una parte nueva con el mismo `time_updated` de la sesión también cambia la firma.
    base.parte("prt_3", "msg_2", "ses_1", 2_100, parte_de_texto("Otra parte."));
    base.consolidar();
    let despues = lector.firma(&candidato).unwrap().unwrap();
    assert_eq!(despues, (5_000, 3));
    assert_ne!(antes, despues);

    assert_eq!(lector.firma(&base.candidato("ses_inexistente")).unwrap(), None);
}

#[test]
fn opencode_abre_bases_en_rutas_con_espacios_y_caracteres_especiales() {
    let dir = tempfile::tempdir().unwrap();
    let carpeta = dir.path().join("con espacio #1 al 100%");
    fs::create_dir(&carpeta).unwrap();
    let base = BaseOpenCode::nueva(&carpeta);
    sesion_sencilla(&base, "ses_1", 5_000);
    base.consolidar();
    let lector = LectorOpenCode { base: base.ruta.clone() };

    let candidatos = lector.candidatos(&["D:/demo".to_owned()]).unwrap();

    assert_eq!(candidatos, [base.candidato("ses_1")]);
    assert_eq!(lector.firma(&candidatos[0]).unwrap(), Some((5_000, 2)));
    let c = lector.leer(&candidatos[0], &patrones()).unwrap().unwrap();
    assert_eq!(c.sesion, "ses_1");
}

/// Árbol de Antigravity de prueba: `<carpeta>/.gemini/antigravity` con `brain/<id>/` y
/// `conversations/<id>.db`. `.gemini` es el padre de la raíz: el lector descarta las rutas que
/// caen dentro de él.
struct Antigravity {
    raiz: PathBuf,
}

impl Antigravity {
    fn nueva(carpeta: &Path) -> Self {
        let raiz = carpeta.join(".gemini").join("antigravity");
        fs::create_dir_all(raiz.join("conversations")).unwrap();
        Self { raiz }
    }

    fn transcripcion(&self, id: &str) -> PathBuf {
        self.raiz
            .join("brain")
            .join(id)
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl")
    }

    /// Escribe la transcripción de la conversación, un paso por línea.
    fn escribir_transcripcion(&self, id: &str, pasos: &[Value]) {
        let ruta = self.transcripcion(id);
        fs::create_dir_all(ruta.parent().unwrap()).unwrap();
        let texto: String = pasos.iter().map(|paso| format!("{paso}\n")).collect();
        fs::write(ruta, texto).unwrap();
    }

    /// Escribe un archivo dentro de `brain/<id>/` y le fija la fecha de modificación.
    fn archivo(&self, id: &str, relativa: &str, texto: &str, modificado: u64) {
        let ruta = self.raiz.join("brain").join(id).join(relativa);
        fs::create_dir_all(ruta.parent().unwrap()).unwrap();
        fs::write(&ruta, texto).unwrap();
        fs::File::options()
            .write(true)
            .open(&ruta)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(modificado))
            .unwrap();
    }

    /// Base de la conversación con `trajectory_metadata_blob` y, si se pasan blobs de ejecutor,
    /// `executor_metadata`. Lleva además una tabla `credential` con una ruta dentro de `D:/demo`
    /// que el lector nunca debe consultar.
    fn base(&self, id: &str, trayectoria: &[Vec<u8>], ejecutor: Option<&[Vec<u8>]>) {
        let ruta = self.raiz.join("conversations").join(format!("{id}.db"));
        let conexion = Connection::open(ruta).unwrap();
        conexion
            .execute_batch(
                "CREATE TABLE trajectory_metadata_blob (id TEXT, data BLOB);
                 CREATE TABLE credential (id TEXT, data BLOB);",
            )
            .unwrap();
        for (i, blob) in trayectoria.iter().enumerate() {
            conexion
                .execute(
                    "INSERT INTO trajectory_metadata_blob (id, data) VALUES (?1, ?2)",
                    rusqlite::params![format!("{i:03}"), blob],
                )
                .unwrap();
        }
        if let Some(ejecutor) = ejecutor {
            conexion
                .execute_batch("CREATE TABLE executor_metadata (idx INTEGER, data BLOB)")
                .unwrap();
            for (i, blob) in ejecutor.iter().enumerate() {
                conexion
                    .execute(
                        "INSERT INTO executor_metadata (idx, data) VALUES (?1, ?2)",
                        rusqlite::params![i64::try_from(i).unwrap(), blob],
                    )
                    .unwrap();
            }
        }
        conexion
            .execute(
                "INSERT INTO credential (id, data) VALUES ('c1', ?1)",
                [blob_con_uri("file:///d%3A/demo/credencial")],
            )
            .unwrap();
    }

    /// Conversación con una base cuyo único blob nombra `uri` y una transcripción mínima.
    fn conversacion(&self, id: &str, uri: &str) {
        self.base(id, &[blob_con_uri(uri)], None);
        self.escribir_transcripcion(id, &[paso_de_usuario(0, "hola")]);
    }
}

/// Un campo de texto de protobuf: etiqueta `0x0a`, largo como varint, la URI y el campo
/// siguiente (`0x32`, `0x00`).
fn blob_con_uri(uri: &str) -> Vec<u8> {
    let largo = uri.len();
    let mut blob = vec![0x0a];
    if largo < 0x80 {
        blob.push(u8::try_from(largo).unwrap());
    } else {
        blob.push(u8::try_from(largo & 0x7f).unwrap() | 0x80);
        blob.push(u8::try_from(largo >> 7).unwrap());
    }
    blob.extend_from_slice(uri.as_bytes());
    blob.extend_from_slice(&[0x32, 0x00]);
    blob
}

fn paso_de_usuario(indice: u32, texto: &str) -> Value {
    json!({
        "step_index": indice,
        "source": "USER_EXPLICIT",
        "type": "USER_INPUT",
        "status": "DONE",
        "created_at": format!("2026-05-01T10:00:{indice:02}Z"),
        "content": texto,
    })
}

/// Un paso del modelo (`PLANNER_RESPONSE`) con `content` y llamadas a herramientas opcionales.
fn paso_del_modelo(indice: u32, texto: &str, llamadas: Value) -> Value {
    let mut paso = json!({
        "step_index": indice,
        "source": "MODEL",
        "type": "PLANNER_RESPONSE",
        "status": "DONE",
        "created_at": format!("2026-05-01T10:00:{indice:02}Z"),
        "tool_calls": llamadas,
    });
    if !texto.is_empty() {
        paso["content"] = json!(texto);
    }
    paso
}

/// Un paso `GENERIC`: la salida de una herramienta.
fn paso_generico(indice: u32, texto: &str) -> Value {
    json!({
        "step_index": indice,
        "source": "SYSTEM",
        "type": "GENERIC",
        "status": "DONE",
        "created_at": format!("2026-05-01T10:00:{indice:02}Z"),
        "content": texto,
    })
}

#[test]
fn antigravity_lee_transcripcion_y_espacio_de_trabajo() {
    let dir = tempfile::tempdir().unwrap();
    let antigravity = Antigravity::nueva(dir.path());
    // La base no tiene `executor_metadata`: el lector debe tolerarlo.
    antigravity.base("conv-1", &[blob_con_uri("file:///d%3A/demo%20uno/src")], None);
    let mut respuesta = paso_del_modelo(
        1,
        "Listo",
        json!([
            {"name": "run_command", "args": {"CommandLine": "cargo test", "Cwd": "d:/demo uno"}},
            {"name": "write_to_file", "args": {
                "TargetFile": "d:/demo uno/src/a.rs", "CodeContent": "contenido-escrito"}},
        ]),
    );
    respuesta["thinking"] = json!("pensamiento-oculto");
    respuesta["model"] = json!("modelo-demo");
    respuesta["input_tokens"] = json!(10);
    respuesta["output_tokens"] = json!(5);
    antigravity.escribir_transcripcion(
        "conv-1",
        &[
            paso_de_usuario(0, "agrega la prueba"),
            respuesta,
            paso_generico(2, "test result: ok. 3 passed"),
            // Los argumentos también llegan como un texto que contiene JSON.
            paso_del_modelo(
                3,
                "",
                json!([{"name": "edit_file", "args": "{\"Path\":\"d:/demo uno/src/b.rs\"}"}]),
            ),
        ],
    );
    antigravity.archivo("conv-1", "plan.md", "Plan de trabajo", 1_700_000_000);
    antigravity.archivo("conv-1", "walkthrough.md", "Resumen del trabajo", 1_800_000_000);
    // Lo que no es un `.md` de primer nivel no es un artefacto.
    antigravity.archivo("conv-1", "notas.txt", "NOTAS-NO-MD", 1_700_000_000);
    antigravity.archivo("conv-1", "sub/oculto.md", "OCULTO-DE-SUBCARPETA", 1_700_000_000);
    let lector = LectorAntigravity { raiz: antigravity.raiz.clone() };

    let candidatos = lector.candidatos(&["D:/demo uno".to_owned()]).unwrap();
    assert_eq!(candidatos, [antigravity.transcripcion("conv-1")]);
    assert_eq!(lector.candidatos_historicos(&["D:/demo uno".to_owned()]).unwrap(), candidatos);
    assert!(lector.firma(&candidatos[0]).unwrap().is_some());
    let c = lector.leer(&candidatos[0], &patrones()).unwrap().unwrap();

    assert_eq!(lector.herramienta(), "antigravity");
    assert_eq!(c.herramienta, "antigravity");
    assert_eq!(c.sesion, "conv-1");
    assert_eq!(c.cwd, "d:/demo uno/src");
    assert_eq!(c.rama, None);
    assert_eq!(c.modelo.as_deref(), Some("modelo-demo"));
    assert_eq!(c.tokens, Some(Tokens { entrada: 10, salida: 5 }));
    assert_eq!(c.inicio.to_rfc3339(), "2026-05-01T10:00:00+00:00");
    assert_eq!(c.fin.timestamp(), 1_800_000_000);

    let textos: Vec<_> = c.mensajes.iter().map(|m| (m.n, m.rol, m.texto.as_str())).collect();
    assert_eq!(
        textos,
        [
            (1, Rol::Usuario, "agrega la prueba"),
            (2, Rol::Asistente, "Listo"),
            (3, Rol::Asistente, "Artefacto plan.md\n\nPlan de trabajo"),
            (4, Rol::Asistente, "Artefacto walkthrough.md\n\nResumen del trabajo"),
        ]
    );
    assert_eq!(c.mensajes[1].fecha.to_rfc3339(), "2026-05-01T10:00:01+00:00");
    assert_eq!(c.mensajes[2].fecha.timestamp(), 1_700_000_000);
    assert_eq!(c.mensajes[3].fecha.timestamp(), 1_800_000_000);

    let ediciones: Vec<_> = c.ediciones.iter().map(|e| (e.ruta.as_str(), e.n_mensaje)).collect();
    assert_eq!(ediciones, [("d:/demo uno/src/a.rs", 2), ("d:/demo uno/src/b.rs", 2)]);

    assert_eq!(c.pruebas.len(), 1, "{:?}", c.pruebas);
    assert_eq!(c.pruebas[0].comando, "cargo test");
    assert_eq!(c.pruebas[0].n_mensaje, 2);
    assert_eq!(c.pruebas[0].exit_code, None);
    assert!(c.pruebas[0].extracto.contains("3 passed"));

    let volcado = format!("{c:?}");
    for prohibido in ["pensamiento-oculto", "contenido-escrito", "NOTAS-NO-MD", "OCULTO-DE-SUBCARPETA"] {
        assert!(!volcado.contains(prohibido), "se coló {prohibido}");
    }
}

#[test]
fn antigravity_sin_espacio_de_trabajo_no_se_copia() {
    let dir = tempfile::tempdir().unwrap();
    let antigravity = Antigravity::nueva(dir.path());
    antigravity.base("sin-uri", &[vec![0x0a, 0x03, b'a', b'b', b'c']], None);
    antigravity.escribir_transcripcion("sin-uri", &[paso_de_usuario(0, "hola")]);
    // Sin base no hay forma de saber de qué proyecto es.
    antigravity.escribir_transcripcion("sin-base", &[paso_de_usuario(0, "hola")]);
    let lector = LectorAntigravity { raiz: antigravity.raiz.clone() };

    assert_eq!(espacio_de_trabajo(&antigravity.raiz, "sin-uri").unwrap(), None);
    assert_eq!(espacio_de_trabajo(&antigravity.raiz, "sin-base").unwrap(), None);
    // La tabla `credential` nombra `d:/demo/credencial`, pero no se consulta.
    assert!(lector.candidatos(&["D:/demo".to_owned()]).unwrap().is_empty());
    for id in ["sin-uri", "sin-base"] {
        let leida = lector.leer(&antigravity.transcripcion(id), &patrones()).unwrap();
        assert!(leida.is_none(), "{id}");
    }
}

#[test]
fn antigravity_ignora_espacio_de_gemini() {
    let dir = tempfile::tempdir().unwrap();
    let antigravity = Antigravity::nueva(dir.path());
    let propia = format!(
        "file:///{}/builtin/x",
        antigravity.raiz.to_string_lossy().replace('\\', "/")
    );
    // Las dos rutas en un mismo blob, y en dos filas.
    let juntas = [blob_con_uri(&propia), blob_con_uri("file:///d%3A/demo")].concat();
    antigravity.base("con-demo", &[juntas], None);
    antigravity.base(
        "en-filas",
        &[blob_con_uri(&propia), blob_con_uri("file:///d%3A/demo")],
        None,
    );
    antigravity.base("solo-gemini", &[blob_con_uri(&propia)], None);
    antigravity.escribir_transcripcion("con-demo", &[paso_de_usuario(0, "hola")]);
    antigravity.escribir_transcripcion("solo-gemini", &[paso_de_usuario(0, "hola")]);
    let lector = LectorAntigravity { raiz: antigravity.raiz.clone() };

    for id in ["con-demo", "en-filas"] {
        assert_eq!(
            espacio_de_trabajo(&antigravity.raiz, id).unwrap().as_deref(),
            Some("d:/demo"),
            "{id}"
        );
    }
    assert_eq!(espacio_de_trabajo(&antigravity.raiz, "solo-gemini").unwrap(), None);

    let candidatos = lector.candidatos(&["D:/demo".to_owned()]).unwrap();
    assert_eq!(candidatos, [antigravity.transcripcion("con-demo")]);
    let c = lector.leer(&candidatos[0], &patrones()).unwrap().unwrap();
    assert_eq!(c.cwd, "d:/demo");
    let leida = lector.leer(&antigravity.transcripcion("solo-gemini"), &patrones()).unwrap();
    assert!(leida.is_none());
}

#[test]
fn antigravity_lee_el_largo_de_uno_y_dos_bytes_y_cae_a_la_regex() {
    let dir = tempfile::tempdir().unwrap();
    let antigravity = Antigravity::nueva(dir.path());
    // Más de 127 bytes: el largo ocupa dos bytes del varint. El `2` que sigue a la URI no es
    // parte de ella.
    let larga = format!("file:///d%3A/demo/{}fin", "carpeta-larga/".repeat(10));
    assert!(larga.len() > 0x7f);
    antigravity.base("largo", &[blob_con_uri(&larga)], None);
    // Largo que se sale del blob: se busca la URI con la regex, que termina en el primer
    // byte de control.
    let mut incoherente = vec![0x0a, 0x7f];
    incoherente.extend_from_slice(b"file:///d%3A/demo/otra\x00");
    antigravity.base("incoherente", &[incoherente], None);
    // Largo de un solo byte que no cubre ni el prefijo `file:///`.
    let mut corto = vec![0x0a, 0x03];
    corto.extend_from_slice(b"file:///e%3A/demo/corta\x00");
    antigravity.base("corto", &[corto], None);

    let cwd = |id: &str| espacio_de_trabajo(&antigravity.raiz, id).unwrap();
    assert_eq!(
        cwd("largo").as_deref(),
        Some(format!("d:/demo/{}fin", "carpeta-larga/".repeat(10)).as_str())
    );
    assert_eq!(cwd("incoherente").as_deref(), Some("d:/demo/otra"));
    assert_eq!(cwd("corto").as_deref(), Some("e:/demo/corta"));
}

#[test]
fn antigravity_busca_el_espacio_en_executor_metadata_despues_de_la_trayectoria() {
    let dir = tempfile::tempdir().unwrap();
    let antigravity = Antigravity::nueva(dir.path());
    let sin_uri = vec![0x0a, 0x01, b'x'];
    antigravity.base(
        "solo-ejecutor",
        &[sin_uri.clone()],
        Some(&[sin_uri.clone(), blob_con_uri("file:///d%3A/demo/ejecutor")]),
    );
    antigravity.base(
        "ambos",
        &[blob_con_uri("file:///d%3A/demo/trayectoria")],
        Some(&[blob_con_uri("file:///d%3A/demo/ejecutor")]),
    );
    // Se recorre por `id` y por `idx`, no por el orden en que se insertaron.
    let conexion = Connection::open(antigravity.raiz.join("conversations/ordenado.db")).unwrap();
    conexion
        .execute_batch(
            "CREATE TABLE trajectory_metadata_blob (id TEXT, data BLOB);
             CREATE TABLE executor_metadata (idx INTEGER, data BLOB);",
        )
        .unwrap();
    for (id, uri) in [("b", "file:///d%3A/demo/segundo"), ("a", "file:///d%3A/demo/primero")] {
        conexion
            .execute(
                "INSERT INTO trajectory_metadata_blob (id, data) VALUES (?1, ?2)",
                rusqlite::params![id, blob_con_uri(uri)],
            )
            .unwrap();
    }
    drop(conexion);

    let cwd = |id: &str| espacio_de_trabajo(&antigravity.raiz, id).unwrap();
    assert_eq!(cwd("solo-ejecutor").as_deref(), Some("d:/demo/ejecutor"));
    assert_eq!(cwd("ambos").as_deref(), Some("d:/demo/trayectoria"));
    assert_eq!(cwd("ordenado").as_deref(), Some("d:/demo/primero"));
}

#[test]
fn antigravity_solo_ofrece_conversaciones_de_las_ubicaciones() {
    let dir = tempfile::tempdir().unwrap();
    let antigravity = Antigravity::nueva(dir.path());
    antigravity.conversacion("a", "file:///d%3A/demo%20uno");
    antigravity.conversacion("b", "file:///D%3A/Demo%20Uno/sub/carpeta");
    antigravity.conversacion("c", "file:///d%3A/otro");
    // Un nombre que empieza igual no es una subcarpeta.
    antigravity.conversacion("d", "file:///d%3A/demo%20uno-otro");
    let lector = LectorAntigravity { raiz: antigravity.raiz.clone() };

    let candidatos = lector.candidatos(&["D:/demo uno".to_owned()]).unwrap();

    assert_eq!(candidatos, [antigravity.transcripcion("a"), antigravity.transcripcion("b")]);
    // Sin la carpeta `brain` o sin la raíz no hay candidatos.
    let sin_brain = tempfile::tempdir().unwrap();
    let vacio = LectorAntigravity { raiz: sin_brain.path().join("no-existe") };
    assert!(vacio.candidatos(&["D:/demo uno".to_owned()]).unwrap().is_empty());
}

#[test]
fn antigravity_atribuye_la_salida_del_generic_a_su_llamada() {
    let dir = tempfile::tempdir().unwrap();
    let antigravity = Antigravity::nueva(dir.path());
    antigravity.base("conv", &[blob_con_uri("file:///d%3A/demo")], None);
    antigravity.escribir_transcripcion(
        "conv",
        &[
            paso_de_usuario(0, "corre todo"),
            paso_del_modelo(
                1,
                "Corro las pruebas",
                json!([{"name": "run_command", "args": {"CommandLine": "cargo test"}}]),
            ),
            paso_generico(2, "error: falló una prueba\nExit code: 101"),
            // La lectura va primero: su salida no es la de la prueba que le sigue.
            paso_del_modelo(
                3,
                "",
                json!([
                    {"name": "view_file", "args": {"AbsolutePath": "d:/demo/README.md"}},
                    {"name": "run_command", "args": {"CommandLine": "pytest -q"}},
                ]),
            ),
            paso_generico(4, "SALIDA-DE-LECTURA"),
            paso_generico(5, "2 passed in 0.1s"),
            paso_del_modelo(
                6,
                "",
                json!([{"name": "run_command", "args": {"CommandLine": "git status"}}]),
            ),
            paso_generico(7, "SALIDA-DE-GIT"),
            // Una salida sin llamada pendiente se descarta.
            paso_generico(8, "SALIDA-SUELTA"),
            json!({"step_index": 9, "type": "SYSTEM_MESSAGE", "created_at": "2026-05-01T10:00:09Z",
                "content": "MENSAJE-DE-SISTEMA"}),
            json!({"step_index": 10, "type": "CHECKPOINT", "created_at": "2026-05-01T10:00:10Z",
                "content": "RESUMEN-DE-CHECKPOINT"}),
            json!({"step_index": 11, "type": "ERROR_MESSAGE", "created_at": "2026-05-01T10:00:11Z",
                "content": "ERROR-DE-HERRAMIENTA"}),
        ],
    );
    let lector = LectorAntigravity { raiz: antigravity.raiz.clone() };

    let c = lector
        .leer(&antigravity.transcripcion("conv"), &patrones())
        .unwrap()
        .unwrap();

    assert_eq!(c.pruebas.len(), 2, "{:?}", c.pruebas);
    assert_eq!(c.pruebas[0].comando, "cargo test");
    assert_eq!(c.pruebas[0].exit_code, Some(101));
    assert_eq!(c.pruebas[0].n_mensaje, 2);
    assert!(c.pruebas[0].extracto.contains("falló una prueba"));
    assert_eq!(c.pruebas[1].comando, "pytest -q");
    assert_eq!(c.pruebas[1].exit_code, None);
    assert!(c.pruebas[1].extracto.contains("2 passed"));
    assert!(!c.pruebas[1].extracto.contains("SALIDA-DE-LECTURA"));

    let textos: Vec<_> = c.mensajes.iter().map(|m| m.texto.as_str()).collect();
    assert_eq!(textos, ["corre todo", "Corro las pruebas"]);
    let volcado = format!("{c:?}");
    for prohibido in [
        "SALIDA-DE-LECTURA",
        "SALIDA-DE-GIT",
        "SALIDA-SUELTA",
        "MENSAJE-DE-SISTEMA",
        "RESUMEN-DE-CHECKPOINT",
        "ERROR-DE-HERRAMIENTA",
    ] {
        assert!(!volcado.contains(prohibido), "se coló {prohibido}");
    }
}

#[test]
fn antigravity_no_escribe_junto_a_sus_archivos() {
    let dir = tempfile::tempdir().unwrap();
    let antigravity = Antigravity::nueva(dir.path());
    antigravity.base("conv", &[blob_con_uri("file:///d%3A/demo")], None);
    antigravity.escribir_transcripcion("conv", &[paso_de_usuario(0, "hola")]);
    antigravity.archivo("conv", "plan.md", "Plan", 1_700_000_000);
    let lector = LectorAntigravity { raiz: antigravity.raiz.clone() };
    let carpetas = [
        antigravity.raiz.join("conversations"),
        antigravity.raiz.join("brain/conv"),
        antigravity.raiz.join("brain/conv/.system_generated/logs"),
    ];
    let antes: Vec<_> = carpetas.iter().map(|carpeta| instantanea(carpeta)).collect();

    let candidatos = lector.candidatos(&["D:/demo".to_owned()]).unwrap();
    assert_eq!(candidatos.len(), 1);
    assert!(lector.firma(&candidatos[0]).unwrap().is_some());
    let c = lector.leer(&candidatos[0], &patrones()).unwrap().unwrap();
    assert_eq!(c.mensajes.len(), 2);

    let despues: Vec<_> = carpetas.iter().map(|carpeta| instantanea(carpeta)).collect();
    assert_eq!(despues, antes);
}

/// Una conversación en `d:/demo` con una sola pregunta del usuario y los pasos que siguen.
fn conversacion_con_pasos(antigravity: &Antigravity, id: &str, pasos: Vec<Value>) {
    antigravity.base(id, &[blob_con_uri("file:///d%3A/demo")], None);
    let mut todos = vec![paso_de_usuario(0, "agrega la prueba y córrela")];
    todos.extend(pasos);
    antigravity.escribir_transcripcion(id, &todos);
}

fn llamada_de_escritura(ruta: &str) -> Value {
    json!({"name": "write_to_file", "args": {"TargetFile": ruta, "CodeContent": "contenido"}})
}

#[test]
fn antigravity_cada_llamada_tiene_su_generic_en_el_orden_de_la_respuesta() {
    // El formato real: una respuesta con n llamadas va seguida de n pasos `GENERIC`, uno por
    // llamada y en el mismo orden. La prueba está entre una escritura y una vista de archivo.
    let dir = tempfile::tempdir().unwrap();
    let antigravity = Antigravity::nueva(dir.path());
    conversacion_con_pasos(
        &antigravity,
        "tres-llamadas",
        vec![
            paso_del_modelo(
                1,
                "Escribo, pruebo y reviso",
                json!([
                    llamada_de_escritura("d:/demo/src/a.rs"),
                    {"name": "run_command", "args": {"CommandLine": "cargo test"}},
                    {"name": "view_file", "args": {"AbsolutePath": "d:/demo/README.md"}},
                ]),
            ),
            paso_generico(2, "CONFIRMACION-DE-ESCRITURA"),
            paso_generico(3, "test result: ok. 3 passed\nExit code: 0"),
            paso_generico(4, "SALIDA-DE-VISTA"),
        ],
    );
    let lector = LectorAntigravity { raiz: antigravity.raiz.clone() };

    let c = lector
        .leer(&antigravity.transcripcion("tres-llamadas"), &patrones())
        .unwrap()
        .unwrap();

    assert_eq!(c.pruebas.len(), 1, "{:?}", c.pruebas);
    assert_eq!(c.pruebas[0].comando, "cargo test");
    assert_eq!(c.pruebas[0].exit_code, Some(0));
    assert!(c.pruebas[0].extracto.contains("3 passed"), "{:?}", c.pruebas[0]);
    assert_eq!(c.ediciones.len(), 1);
    let volcado = format!("{c:?}");
    for prohibido in ["CONFIRMACION-DE-ESCRITURA", "SALIDA-DE-VISTA"] {
        assert!(!volcado.contains(prohibido), "se coló {prohibido}");
    }
}

#[test]
fn antigravity_con_escritura_y_prueba_la_prueba_recibe_la_segunda_salida() {
    let dir = tempfile::tempdir().unwrap();
    let antigravity = Antigravity::nueva(dir.path());
    conversacion_con_pasos(
        &antigravity,
        "dos-llamadas",
        vec![
            paso_del_modelo(
                1,
                "Escribo y pruebo",
                json!([
                    llamada_de_escritura("d:/demo/src/a.rs"),
                    {"name": "run_command", "args": {"CommandLine": "cargo test"}},
                ]),
            ),
            paso_generico(2, "CONFIRMACION-DE-ESCRITURA"),
            paso_generico(3, "test result: ok. 3 passed"),
        ],
    );
    let lector = LectorAntigravity { raiz: antigravity.raiz.clone() };

    let c = lector
        .leer(&antigravity.transcripcion("dos-llamadas"), &patrones())
        .unwrap()
        .unwrap();

    assert_eq!(c.pruebas.len(), 1, "{:?}", c.pruebas);
    assert_eq!(c.pruebas[0].comando, "cargo test");
    assert!(c.pruebas[0].extracto.contains("3 passed"), "{:?}", c.pruebas[0]);
    assert!(!format!("{c:?}").contains("CONFIRMACION-DE-ESCRITURA"));
}

#[test]
fn antigravity_un_error_en_lugar_de_la_salida_se_reinicia_con_la_siguiente_respuesta() {
    // Si la llamada falla, en lugar de su `GENERIC` aparece un `ERROR_MESSAGE`. La prueba que no
    // llegó a correr queda sin extracto y la respuesta siguiente empieza con la cola limpia.
    let dir = tempfile::tempdir().unwrap();
    let antigravity = Antigravity::nueva(dir.path());
    conversacion_con_pasos(
        &antigravity,
        "con-error",
        vec![
            paso_del_modelo(
                1,
                "Pruebo",
                json!([{"name": "run_command", "args": {"CommandLine": "cargo test"}}]),
            ),
            json!({"step_index": 2, "type": "ERROR_MESSAGE", "created_at": "2026-05-01T10:00:02Z",
                "content": "ERROR-DE-HERRAMIENTA"}),
            paso_del_modelo(
                3,
                "Reintento",
                json!([
                    llamada_de_escritura("d:/demo/src/a.rs"),
                    {"name": "run_command", "args": {"CommandLine": "pytest -q"}},
                ]),
            ),
            paso_generico(4, "CONFIRMACION-DE-ESCRITURA"),
            paso_generico(5, "2 passed in 0.1s"),
        ],
    );
    let lector = LectorAntigravity { raiz: antigravity.raiz.clone() };

    let c = lector
        .leer(&antigravity.transcripcion("con-error"), &patrones())
        .unwrap()
        .unwrap();

    let prueba = |comando: &str| c.pruebas.iter().find(|prueba| prueba.comando == comando);
    assert_eq!(c.pruebas.len(), 2, "{:?}", c.pruebas);
    let fallida = prueba("cargo test").unwrap();
    assert_eq!((fallida.extracto.as_str(), fallida.exit_code), ("", None));
    assert!(prueba("pytest -q").unwrap().extracto.contains("2 passed"));
    let volcado = format!("{c:?}");
    for prohibido in ["ERROR-DE-HERRAMIENTA", "CONFIRMACION-DE-ESCRITURA"] {
        assert!(!volcado.contains(prohibido), "se coló {prohibido}");
    }
}

#[test]
fn antigravity_un_error_vacia_la_cola_y_una_salida_posterior_no_se_atribuye() {
    // Con dos llamadas, un `ERROR_MESSAGE` seguido de un `GENERIC` no dice a cuál pertenece la
    // salida: es preferible perder la de la prueba que copiar la de otra herramienta.
    let dir = tempfile::tempdir().unwrap();
    let antigravity = Antigravity::nueva(dir.path());
    conversacion_con_pasos(
        &antigravity,
        "error-y-salida",
        vec![
            paso_del_modelo(
                1,
                "Pruebo y reviso",
                json!([
                    {"name": "run_command", "args": {"CommandLine": "cargo test"}},
                    {"name": "view_file", "args": {"AbsolutePath": "d:/demo/README.md"}},
                ]),
            ),
            json!({"step_index": 2, "type": "ERROR_MESSAGE", "created_at": "2026-05-01T10:00:02Z",
                "content": "ERROR-DE-HERRAMIENTA"}),
            paso_generico(3, "SALIDA-TRAS-ERROR"),
        ],
    );
    let lector = LectorAntigravity { raiz: antigravity.raiz.clone() };

    let c = lector
        .leer(&antigravity.transcripcion("error-y-salida"), &patrones())
        .unwrap()
        .unwrap();

    assert_eq!(c.pruebas.len(), 1, "{:?}", c.pruebas);
    assert_eq!(c.pruebas[0].comando, "cargo test");
    assert_eq!((c.pruebas[0].extracto.as_str(), c.pruebas[0].exit_code), ("", None));
    let volcado = format!("{c:?}");
    for prohibido in ["SALIDA-TRAS-ERROR", "ERROR-DE-HERRAMIENTA"] {
        assert!(!volcado.contains(prohibido), "se coló {prohibido}");
    }
}

#[test]
fn opencode_v2_y_filtra_subagentes_y_lee_wal_sin_escribir() {
    let dir = tempfile::tempdir().unwrap();
    let ruta_db = dir.path().join("opencode.db");
    let conexion = Connection::open(&ruta_db).unwrap();
    conexion.execute_batch("PRAGMA journal_mode = WAL;").unwrap();
    // Esquema v2 sin columna `id` en `session_part` y sin consolidar el WAL.
    conexion
        .execute_batch(
            "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, parent_id TEXT, directory TEXT, title TEXT, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL);
             CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL);
             CREATE TABLE session_part (message_id TEXT NOT NULL, session_id TEXT NOT NULL, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL);",
        )
        .unwrap();
    conexion
        .execute(
            "INSERT INTO session_v2 VALUES ('ses_main', NULL, 'D:/demo', 'Principal', 1000, 9000),
                                            ('ses_sub', 'ses_main', 'D:/demo', 'Subagente', 2000, 8000)",
            [],
        )
        .unwrap();
    conexion
        .execute(
            "INSERT INTO session_message VALUES ('m1', 'ses_main', 1100, 1100, ?1),
                                                ('m2', 'ses_main', 2000, 2000, ?2),
                                                ('m3', 'ses_sub', 2100, 2100, ?1)",
            rusqlite::params![
                json!({"role": "user"}).to_string(),
                mensaje_de_asistente("gpt-5", 20, 10).to_string(),
            ],
        )
        .unwrap();
    conexion
        .execute(
            "INSERT INTO session_part VALUES ('m1', 'ses_main', 1100, 1100, ?1),
                                             ('m2', 'ses_main', 2000, 2000, ?2),
                                             ('m3', 'ses_sub', 2100, 2100, ?3)",
            rusqlite::params![
                parte_de_texto("Revisa el esquema v2").to_string(),
                parte_de_texto("Listo en sesion principal").to_string(),
                parte_de_texto("Trabajo del subagente").to_string(),
            ],
        )
        .unwrap();

    let antes = instantanea(dir.path());
    assert!(antes["opencode.db-wal"].0 > 0);
    let lector = LectorOpenCode { base: ruta_db.clone() };
    let candidatos = lector.candidatos(&["D:/demo".to_owned()]).unwrap();
    assert_eq!(candidatos.len(), 1);
    assert!(candidatos[0].to_string_lossy().ends_with("#ses_main"));
    assert!(lector.firma(&candidatos[0]).unwrap().is_some());
    let c = lector.leer(&candidatos[0], &patrones()).unwrap().unwrap();
    assert_eq!(c.mensajes.len(), 2);
    assert_eq!(c.mensajes[1].texto, "Listo en sesion principal");
    // Al leer directamente el subagente devuelve None.
    let sub = PathBuf::from(format!("{}#ses_sub", ruta_db.display()));
    assert!(lector.leer(&sub, &patrones()).unwrap().is_none());
    // La carpeta de origen sigue intacta.
    assert_eq!(instantanea(dir.path()), antes);
}

#[test]
fn antigravity_formato_real_async_wal_y_subagentes() {
    let dir = tempfile::tempdir().unwrap();
    let antigravity = Antigravity::nueva(dir.path());
    // Base con WAL sin consolidar.
    let ruta_db = antigravity.raiz.join("conversations/conv-real.db");
    let conn = Connection::open(&ruta_db).unwrap();
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         CREATE TABLE trajectory_metadata_blob (id INTEGER, data BLOB);
         INSERT INTO trajectory_metadata_blob VALUES (1, ?1);",
    )
    .unwrap();
    conn.execute(
        "UPDATE trajectory_metadata_blob SET data = ?1 WHERE id = 1",
        [blob_con_uri("file:///d%3A/demo%20wal")],
    )
    .unwrap();

    let logs = antigravity.raiz.join("brain/conv-real/.system_generated/logs");
    fs::create_dir_all(&logs).unwrap();
    // `transcript.jsonl` truncado vs `transcript_full.jsonl` completo.
    fs::write(logs.join("transcript.jsonl"), paso_de_usuario(0, "TRUNCADO").to_string() + "\n").unwrap();
    let pasos = [
        paso_de_usuario(0, "Corre las pruebas"),
        json!({
            "step_index": 1, "source": "MODEL", "type": "PLANNER_RESPONSE",
            "created_at": "2026-05-01T10:00:05Z", "model": "gemini-pro",
            "input_tokens": 100, "cache_read_tokens": 400, "output_tokens": 25,
            "content": "Lanzando pruebas",
            "tool_calls": [
                {"name": "run_command", "args": {"CommandLine": "\"cargo test\""}},
                {"name": "edit_file", "args": {"Path": "\"d:\\\\demo wal\\\\src\\\\lib.rs\""}}
            ]
        }),
        paso_generico(2, "Tool is running as a background task with task id: conv-real/task-7\n"),
        paso_generico(3, "Edited cleanly"),
        json!({
            "step_index": 4, "source": "SYSTEM", "type": "SYSTEM_MESSAGE",
            "created_at": "2026-05-01T10:00:15Z",
            "content": "Task id \"conv-real/task-7\" finished with result:\nCommand exited with code 1.\n\nCommand output:\n2 failed"
        }),
    ];
    fs::write(
        logs.join("transcript_full.jsonl"),
        pasos.iter().map(Value::to_string).collect::<Vec<_>>().join("\n") + "\n",
    )
    .unwrap();
    // Artefacto más antiguo que el último turno de la transcripción.
    antigravity.archivo("conv-real", "plan.md", "Plan previo", 1_700_000_000);

    // Subagente que empieza con SYSTEM_MESSAGE: debe ignorarse.
    antigravity.base("sub-1", &[blob_con_uri("file:///d%3A/demo%20wal")], None);
    let logs_sub = antigravity.raiz.join("brain/sub-1/.system_generated/logs");
    fs::create_dir_all(&logs_sub).unwrap();
    fs::write(
        logs_sub.join("transcript_full.jsonl"),
        json!({
            "step_index": 0, "source": "SYSTEM", "type": "SYSTEM_MESSAGE",
            "created_at": "2026-05-01T10:00:10Z",
            "content": "[Message] sender=conv-real content=Investiga esto"
        })
        .to_string()
            + "\n",
    )
    .unwrap();
    let antes_convs = instantanea(&antigravity.raiz.join("conversations"));

    let lector = LectorAntigravity { raiz: antigravity.raiz.clone() };
    let candidatos = lector.candidatos(&["D:/demo wal".to_owned()]).unwrap();
    assert_eq!(candidatos, [logs.join("transcript_full.jsonl")]);
    let c = lector.leer(&candidatos[0], &patrones()).unwrap().unwrap();

    assert_eq!(c.cwd, "d:/demo wal");
    assert_eq!(c.tokens, Some(Tokens { entrada: 500, salida: 25 }));
    assert_eq!(c.ediciones.len(), 1);
    assert_eq!(c.ediciones[0].ruta, r"d:\demo wal\src\lib.rs");
    assert_eq!(c.pruebas.len(), 1);
    assert_eq!(c.pruebas[0].comando, "cargo test");
    assert_eq!(c.pruebas[0].exit_code, Some(1));
    assert!(c.pruebas[0].extracto.contains("2 failed"));
    assert_eq!(
        c.fin,
        chrono::DateTime::parse_from_rfc3339("2026-05-01T10:00:15Z")
            .unwrap()
            .to_utc()
    );
    assert!(!c.mensajes.iter().any(|m| m.texto.contains("TRUNCADO")));
    assert_eq!(instantanea(&antigravity.raiz.join("conversations")), antes_convs);
    assert!(lector.leer(&logs_sub.join("transcript_full.jsonl"), &patrones()).unwrap().is_none());
}

#[test]
fn pruebas_windows_comillas_y_go_bun_jest() {
    let ruta = Path::new(env!("CARGO_MANIFEST_DIR")).join("alejandria.example.toml");
    let config = Config::cargar(&ruta).unwrap();
    let patrones = RegexSet::new(config.exclusiones.patrones_pruebas).unwrap();
    let casos = [
        ("cargo.exe test --test web", true),
        ("npm.cmd test", true),
        (r#""C:\Program Files\nodejs\npm.cmd" test"#, true),
        ("cd apps/web && cargo.exe test", true),
        ("go test ./...", true),
        ("bun test src/", true),
        ("npx jest src/app.test.ts", true),
        (r#"git commit -m "fix; cargo test""#, false),
        ("./herramienta vitest run", false),
    ];
    let discrepancias: Vec<_> = casos
        .into_iter()
        .filter(|(comando, esperado)| es_prueba(comando, &patrones) != *esperado)
        .collect();
    assert!(discrepancias.is_empty(), "{discrepancias:?}");
}

#[test]
fn claude_code_tolera_barra_final_sin_sidechain_usage_y_exit_code() {
    let dir = tempfile::tempdir().unwrap();
    let carpeta = dir.path().join("D--Trabajo-Demo");
    fs::create_dir(&carpeta).unwrap();
    let sesion = carpeta.join("ses.jsonl");
    fs::write(&sesion, "").unwrap();
    let lector = LectorClaudeCode { raiz: dir.path().to_path_buf() };
    assert_eq!(lector.candidatos(&[r"D:\Trabajo\Demo\".to_owned()]).unwrap(), [sesion]);

    let c = sesion_sintetica(&lector, &[
        json!({"type": "user", "message": {"content": "Corre pruebas"}}),
        json!({"type": "assistant", "message": {
            "id": "m1",
            "content": [
                {"type": "text", "text": "Ejecutando"},
                {"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "cargo test"}},
                {"type": "tool_use", "id": "t2", "name": "Bash", "input": {"command": "pytest"}}
            ],
            "usage": {"input_tokens": 10, "output_tokens": 4}
        }}),
        // Chunk posterior del mismo mensaje sin `usage`: no debe borrar los tokens anteriores.
        json!({"type": "assistant", "message": {"id": "m1", "content": []}}),
        json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": "t1", "content": "error\nexit code: 2", "is_error": true},
            {"type": "tool_result", "tool_use_id": "t2", "content": "ok"}
        ]}, "toolUseResult": {"exitCode": 0}}),
    ]);
    assert_eq!(c.tokens, Some(Tokens { entrada: 10, salida: 4 }));
    assert_eq!(c.pruebas.len(), 2);
    assert_eq!(c.pruebas[0].exit_code, Some(2));
    assert_eq!(c.pruebas[1].exit_code, Some(0));
}

#[test]
fn codex_shell_array_local_shell_write_stdin_y_filtros() {
    let c = sesion_sintetica(&codex(), &[
        json!({"type": "response_item", "payload": {
            "type": "message", "role": "user",
            "content": [
                {"type": "input_text", "text": "<environment_context>oculto</environment_context>"},
                {"type": "input_text", "text": "Ejecuta las pruebas"}
            ]
        }}),
        json!({"type": "response_item", "payload": {
            "type": "function_call", "call_id": "c_shell", "name": "shell",
            "arguments": r#"{"command": ["bash", "-lc", "cargo test"]}"#
        }}),
        json!({"type": "response_item", "payload": {
            "type": "function_call_output", "call_id": "c_shell",
            "output": "Process exited with code 0\ntest result: ok"
        }}),
        json!({"type": "response_item", "payload": {
            "type": "local_shell_call", "call_id": "c_local",
            "action": {"type": "exec", "command": ["powershell", "-Command", "pytest -q"]}
        }}),
        json!({"type": "response_item", "payload": {
            "type": "local_shell_call_output", "call_id": "c_local",
            "output": {"output": "corriendo", "session_id": 42}
        }}),
        json!({"type": "response_item", "payload": {
            "type": "function_call", "call_id": "c_wait", "name": "write_stdin",
            "arguments": r#"{"session_id": 42}"#
        }}),
        json!({"type": "response_item", "payload": {
            "type": "function_call_output", "call_id": "c_wait",
            "output": {"output": "1 failed", "exit_code": 1}
        }}),
    ]);
    assert_eq!(c.mensajes.len(), 1);
    assert_eq!(c.mensajes[0].texto, "Ejecuta las pruebas");
    assert_eq!(c.pruebas.len(), 2);
    assert_eq!(c.pruebas[0].comando, "cargo test");
    assert_eq!(c.pruebas[0].exit_code, Some(0));
    assert_eq!(c.pruebas[1].comando, "pytest -q");
    assert_eq!(c.pruebas[1].exit_code, Some(1));
    assert!(c.pruebas[1].extracto.contains("1 failed"));
}
