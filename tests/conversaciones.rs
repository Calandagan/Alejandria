use std::fs;
use std::path::{Path, PathBuf};

use alejandria::config::Config;
use alejandria::conversaciones::{
    Lector, Rol, Tokens, codificar_carpeta_claude, es_prueba, guardar_copia, leer_copia,
    listar_copias, mensajes_de_copia,
};
use alejandria::conversaciones::{claude_code::LectorClaudeCode, codex::LectorCodex};
use alejandria::indice::TipoDoc;
use alejandria::secretos::Filtro;
use chrono::{Days, Local};
use regex::RegexSet;
use serde_json::{Value, json};

const JWT: &str = "eyJcanario.cargaFicticia.firmaFicticia";

fn fixture(nombre: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(nombre)
}

fn codex() -> LectorCodex {
    LectorCodex { raiz: PathBuf::new(), dias: 3 }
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

    let hoy = Local::now().date_naive();
    let mut sesiones = Vec::new();
    for fecha in [hoy, hoy - Days::new(1), hoy + Days::new(1)] {
        let carpeta = fecha
            .format("%Y/%m/%d")
            .to_string()
            .split('/')
            .fold(dir.path().to_owned(), |ruta, parte| ruta.join(parte));
        fs::create_dir_all(&carpeta).unwrap();
        let ruta = carpeta.join("sesion.jsonl");
        fs::write(&ruta, "").unwrap();
        sesiones.push(ruta);
    }
    let lector = LectorCodex { raiz: dir.path().to_owned(), dias: 1 };
    let candidatos = lector.candidatos(&[]).unwrap();
    assert_eq!(candidatos[0].as_os_str(), sesiones[0].as_os_str());
    assert_eq!(candidatos.len(), 1);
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
