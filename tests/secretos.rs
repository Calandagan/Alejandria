use std::path::Path;

use alejandria::secretos::{Exclusiones, Filtro, TipoSecreto, recortar};

const CANARIOS: &[(&str, &str)] = &[
    (
        "sk-ant-api03-CANARIOabcdefghijklmnopqrstuvwxyz0123456789",
        "token_proveedor",
    ),
    ("ghp_CANARIOabcdefghijklmnopqrstuvwxyz0123", "token_proveedor"),
    ("AKIACANARIO123456789", "llave_aws"),
    (
        "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJjYW5hcmlvIn0.c2lnbmF0dXJhY2FuYXJpbw",
        "jwt",
    ),
    (
        "-----BEGIN OPENSSH PRIVATE KEY-----\nQ0FOQVJJTw==\n-----END OPENSSH PRIVATE KEY-----",
        "llave_privada",
    ),
    ("password = \"hunter2-canario\"", "contrasena"),
    ("Authorization: Bearer canarioTOKEN1234567890", "bearer"),
    ("postgres://usuario:clave-canario@host/db", "cadena_conexion"),
    ("sk-CANARIOabcdefghijklmnopqrstuvwxyz0123456789", "token_proveedor"),
    ("sk-proj-CANARIOabcdefghijklmnopqrstuvwxyz0123456789", "token_proveedor"),
    ("github_pat_CANARIOabcdefghijklmnopqrstuvwxyz0123", "token_proveedor"),
    ("gho_CANARIOabcdefghijklmnopqrstuvwxyz0123", "token_proveedor"),
    ("xoxb-123456789012-123456789012-canario", "token_proveedor"),
    ("xoxp-123456789012-123456789012-canario", "token_proveedor"),
    ("AIzaCANARIOabcdefghijklmnopqrstuvwxyz01", "token_proveedor"),
    ("ASIACANARIO123456789", "llave_aws"),
    ("eyJhbGciOiJSUzI1NiJ9.eyJzdWIiOiJjYW5hcmlvIn0.c2lnbmF0dXJh", "jwt"),
    (
        "-----BEGIN RSA PRIVATE KEY-----\r\nQ0FOQVJJTw==\r\n-----END RSA PRIVATE KEY-----",
        "llave_privada",
    ),
    ("-----BEGIN EC PRIVATE KEY-----\nQ0FOQVJJTw==\n-----END EC PRIVATE KEY-----", "llave_privada"),
    ("-----BEGIN PRIVATE KEY-----\nQ0FOQVJJTw==\n-----END PRIVATE KEY-----", "llave_privada"),
    (
        "-----BEGIN ENCRYPTED PRIVATE KEY-----\nQ0FOQVJJTw==\n-----END ENCRYPTED PRIVATE KEY-----",
        "llave_privada",
    ),
    ("api_key: valor", "contrasena"),
    ("Passwd='canario con espacios'", "contrasena"),
    ("PWD=canario", "contrasena"),
    (r#""secret": "canario\"con comillas""#, "contrasena"),
    ("api-key=canario", "contrasena"),
    ("TOKEN: canario", "contrasena"),
    ("authorization: bearer canario-con_puntos.123==", "bearer"),
    ("mysql://usuario:clave-canario@host/db", "cadena_conexion"),
    ("mongodb+srv://usuario:clave-canario@host/db", "cadena_conexion"),
    ("rediss://:clave-canario@host:6380/0", "cadena_conexion"),
    ("postgresql://usuario:clave-canario@[::1]:5432/db", "cadena_conexion"),
    ("DB_PASSWORD=supersecreto123", "contrasena"),
    ("CLIENT_SECRET=abc123def456", "contrasena"),
    ("GITHUB_TOKEN=abc123xyz", "contrasena"),
    (
        "CLOUDFLARE_API_TOKEN=Abc123Def456Ghi789Jkl012Mno345Pqr678Stu",
        "contrasena",
    ),
    (
        "AWS_SECRET_ACCESS_KEY=wJalrXUtnFEMIK7MDENGbPxRfiCYEXAMPLEKEY",
        "contrasena",
    ),
    ("R2_SECRET_ACCESS_KEY: 0123456789abcdef0123456789abcdef", "contrasena"),
    ("R2-ACCESS-KEY=canario", "contrasena"),
    ("CLIENT-SECRET-FILE=canario", "contrasena"),
    ("private_key: canario", "contrasena"),
    ("credentials: canario", "contrasena"),
    ("credential: canario", "contrasena"),
    ("token=undefined-canario", "contrasena"),
    (
        "MTA1NjM4OTk2NzQ1ODk2NzU2OA.GabcDe.abcdefghijklmnopqrstuvwxyz0123456789ab",
        "token_proveedor",
    ),
    ("glpat-CANARIOabcdefghij0123", "token_proveedor"),
    ("sk_live_CANARIOabcdefghij0123", "token_proveedor"),
    ("sk_test_CANARIOabcdefghij0123", "token_proveedor"),
    ("rk_live_CANARIOabcdefghij0123", "token_proveedor"),
    ("hf_CANARIOabcdefghij0123", "token_proveedor"),
    ("npm_CANARIOabcdefghij0123", "token_proveedor"),
    ("https://usuario:clave-canario@ejemplo.com/repo.git", "cadena_conexion"),
    (
        "https://oauth2:glpat-CANARIOabcdefghij0123@gitlab.com/x.git",
        "cadena_conexion",
    ),
    ("git+ssh://usuario:clave-canario@ejemplo.com/x.git", "cadena_conexion"),
    ("Authorization: Basic dXNlcjpwYXNzd29yZA==", "contrasena"),
    ("Authorization: Bearer canarioTOKEN1234", "bearer"),
    ("Authorization: Bearer canarioTOKEN123=", "bearer"),
    ("https://usuario:clave-canario@", "cadena_conexion"),
    ("DB_PASSWORD='true'", "contrasena"),
    ("la contraseña es: Hunter2-canario", "contrasena"),
    ("contraseña=Hunter2canario", "contrasena"),
    ("Contrasena: Hunter2canario", "contrasena"),
    ("clave secreta: canario", "contrasena"),
    ("clave privada: canario", "contrasena"),
    ("clave de API: canario", "contrasena"),
    ("clave_secreta=canario", "contrasena"),
    ("clave-api=canario", "contrasena"),
    ("accessToken=canario123xyz", "contrasena"),
    ("refreshToken: canario456", "contrasena"),
    ("authToken = \"canario789\"", "contrasena"),
    ("sessionToken=canario000", "contrasena"),
    ("secretKey: canarioABC", "contrasena"),
    ("privateKey=canario", "contrasena"),
    ("dbPassword=canario", "contrasena"),
    ("myApiKey=canario", "contrasena"),
    ("LICENSE_SIGNING_KEY=canario-clave-privada-123", "contrasena"),
    ("STEAM_PASS=canario-password-123", "contrasena"),
    ("CLOUDFLARE_PASSWORD=canario-password-456", "contrasena"),
    ("X-Auth-Key: canario-header-key-123", "contrasena"),
    ("X-Client-Token: canario-header-token-123", "contrasena"),
    ("la contraseña es hunter2-canario", "contrasena"),
];

const EXCLUSIONES_FIJAS: &[&str] = &[
    "D:/Trabajo/privado/**",
    "**/.env*",
    "**/.dev.vars",
    "**/*.key",
    "**/*.pem",
    "**/*.pfx",
    "**/*.snk",
    "**/*private*key*",
    "**/runtime/**",
    "**/.git/**",
    "**/node_modules/**",
    "**/.venv/**",
    "**/target/**",
    "**/bin/**",
    "**/obj/**",
    "F:/Orion/.env.admin",
    "F:/Orion/admin-output/**",
    "~/.local/share/opencode/auth.json",
    "~/.local/share/opencode/mcp-auth.json",
    "~/.codex/auth.json",
    "~/.claude/.credentials.json",
    "~/.kimi-code/credentials/**",
    "D:/Trabajo/Alejandría/herramientas/**",
];

#[test]
fn elimina_cada_canario() {
    let filtro = Filtro::nuevo();
    let mut fallos = Vec::new();
    for (indice, &(canario, tipo)) in CANARIOS.iter().enumerate() {
        let filtrado = filtro.filtrar(&format!("antes {canario} despues"));
        let tipos: Vec<_> = filtrado.eliminados.iter().map(ToString::to_string).collect();
        if filtrado.texto.contains(canario)
            || !filtrado.texto.contains(&format!("[secreto eliminado: {tipo}]"))
            || !filtrado.texto.starts_with("antes ")
            || !filtrado.texto.ends_with(" despues")
            || tipos != [tipo]
        {
            fallos.push((indice + 1, tipo));
        }
    }
    assert!(fallos.is_empty(), "canarios con fallo (número, tipo): {fallos:?}");
}

#[test]
fn texto_normal_intacto() {
    let texto = "Cambié panel-pc/src/x.py porque el OCR fallaba";
    let filtrado = Filtro::nuevo().filtrar(texto);
    assert_eq!(filtrado.texto, texto);
    assert!(filtrado.eliminados.is_empty());
}

#[test]
fn varios_secretos_en_un_texto() {
    let texto = concat!(
        "password = \"hunter2-canario\"\n",
        "api_key: github_pat_CANARIOabcdefghijklmnopqrstuvwxyz0123\n",
        "postgres://usuario:clave-canario@host/db,AKIACANARIO123456789\n",
        "token: Bearer canarioTOKEN1234567890\n",
        "PWD='otro canario'\n",
        "DB_PASSWORD=\"canario compuesto\"\n",
        "Authorization: Basic dXNlcjpwYXNzd29yZA==\n",
        "la contraseña es: Hunter2-canario\n",
        "authToken = \"canario789\"",
    );
    let filtrado = Filtro::nuevo().filtrar(texto);
    assert_eq!(
        filtrado.texto,
        concat!(
            "password = \"[secreto eliminado: contrasena]\"\n",
            "api_key: [secreto eliminado: token_proveedor]\n",
            "[secreto eliminado: cadena_conexion],[secreto eliminado: llave_aws]\n",
            "token: [secreto eliminado: bearer]\n",
            "PWD='[secreto eliminado: contrasena]'\n",
            "DB_PASSWORD=\"[secreto eliminado: contrasena]\"\n",
            "Authorization: Basic [secreto eliminado: contrasena]\n",
            "la contraseña es: [secreto eliminado: contrasena]\n",
            "authToken = \"[secreto eliminado: contrasena]\"",
        ),
    );
    assert_eq!(
        filtrado.eliminados,
        [
            TipoSecreto::Contrasena,
            TipoSecreto::TokenProveedor,
            TipoSecreto::CadenaConexion,
            TipoSecreto::LlaveAws,
            TipoSecreto::Bearer,
            TipoSecreto::Contrasena,
            TipoSecreto::Contrasena,
            TipoSecreto::Contrasena,
            TipoSecreto::Contrasena,
            TipoSecreto::Contrasena,
        ],
    );
}

#[test]
fn menciones_sin_valor_intactas() {
    let texto = concat!(
        "el token expiró y revisé el password en C:\\Users\\X\\docs\\token.txt\n",
        "token:\n",
        "password =\n",
        "D:\\Trabajo\\Alejandría\\src\\secretos.rs",
    );
    let filtrado = Filtro::nuevo().filtrar(texto);
    assert_eq!(filtrado.texto, texto);
    assert!(filtrado.eliminados.is_empty());
}

#[test]
fn llave_privada_sin_fin() {
    let filtro = Filtro::nuevo();
    let sin_fin = filtro.filtrar("antes -----BEGIN OPENSSH PRIVATE KEY-----\nQ0FOQVJJTwABCDEFGHIJ");
    let con_fin_distinto = filtro.filtrar(concat!(
        "antes -----BEGIN OPENSSH PRIVATE KEY-----\n",
        "Q0FOQVJJTwABCDEFGHIJ\n",
        "-----END RSA PRIVATE KEY-----\n",
        "Q0FOQVJJTwABCDEFGHIJ\n",
        "-----END OPENSSH PRIVATE KEY----- despues",
    ));

    assert_eq!(
        [sin_fin.texto.as_str(), con_fin_distinto.texto.as_str()],
        [
            "antes [secreto eliminado: llave_privada]",
            "antes [secreto eliminado: llave_privada] despues",
        ],
    );
    assert_eq!(sin_fin.eliminados, [TipoSecreto::LlavePrivada]);
    assert_eq!(con_fin_distinto.eliminados, [TipoSecreto::LlavePrivada]);
}

#[test]
fn falsos_positivos_de_codigo() {
    let texto = concat!(
        "if token == null { return }\n",
        "def entrar(password: str):\n",
        "usa autenticación bearer con el token\n",
        "token=>argumento\n",
        "token === otra_variable\n",
        "tokenize=permitido\n",
        "max_tokens=4096\n",
        "passwordlength=10\n",
        "token: null\npassword: None\nsecret: nil\ncredentials: undefined\n",
        "token: true\napi_key: FALSE\npassword: str\npassword: String\n",
        "password: int\npassword: bool\npassword: bytes\npassword: any\npassword: object\n",
        "Authorization: Bearer canarioTOKEN123\n",
        "https://ejemplo.com/repo.git https://usuario@ejemplo.com/repo.git\n",
        "glpat-ejemplo sk_live_ejemplo sk_test_ejemplo rk_live_ejemplo hf_ejemplo npm_ejemplo",
    );
    let filtrado = Filtro::nuevo().filtrar("PRIMARY_KEY");
    assert_eq!(filtrado.texto, "PRIMARY_KEY");
    assert!(filtrado.eliminados.is_empty());
    let filtrado = Filtro::nuevo().filtrar(texto);
    assert_eq!(filtrado.texto, texto);
    assert!(filtrado.eliminados.is_empty());
}

#[test]
fn palabras_que_no_son_secretos() {
    let texto = concat!(
        "Idea clave: usar Cloudflare\n",
        "Punto clave: el launcher\n",
        "Tokenizer = nuevo()\n",
        "max_tokens = 4096\n",
        "tokens = []\n",
        "tokenize = procesar\n",
        "accesstoken = permitido",
    );
    let filtrado = Filtro::nuevo().filtrar(texto);
    assert_eq!(filtrado.texto, texto);
    assert!(filtrado.eliminados.is_empty());
}

#[test]
fn excluye_rutas() {
    let patrones: Vec<String> = EXCLUSIONES_FIJAS.iter().map(ToString::to_string).collect();
    let exclusiones = Exclusiones::desde(&patrones, Path::new("C:/Users/X")).unwrap();

    for ruta in [
        r"D:\Trabajo\privado\a.txt",
        "C:/repo/.dev.vars",
        "F:/Orion/admin-output/k.txt",
        "F:/Orion/.env.admin",
        "C:/Users/X/.codex/auth.json",
        "f:/atlas/runtime/estado.db",
        ".env",
        "D:/TRABAJO/ALEJANDRÍA/HERRAMIENTAS/descargas/catalogo.zip",
        "C:/USERS/X/.KIMI-CODE/CREDENTIALS/acceso.json",
        r"F:\Atlas\docs\CERT.PEM",
    ] {
        assert!(exclusiones.excluida(Path::new(ruta)), "{ruta}");
    }

    for ruta in [
        "F:/Atlas/docs/ARCHITECTURE.md",
        "F:/Atlas/docs/runtime-notas/estado.md",
        "C:/Users/Y/.codex/auth.json",
    ] {
        assert!(!exclusiones.excluida(Path::new(ruta)), "{ruta}");
    }
}

#[test]
fn excluye_rutas_con_prefijo_largo() {
    let patrones = [
        "D:/Trabajo/privado/**".to_owned(),
        "//servidor/recurso/privado/**".to_owned(),
        "~/.codex/auth.json".to_owned(),
    ];
    let exclusiones = Exclusiones::desde(&patrones, Path::new(r"\\?\C:\Users\X")).unwrap();
    let rutas = [
        r"D:\Trabajo\privado\a.txt",
        r"\?\D:\Trabajo\privado\a.txt",
        r"\\?\D:\TRABAJO\PRIVADO\a.txt",
        r"\\servidor\recurso\privado\a.txt",
        r"\?\UNC\servidor\recurso\privado\a.txt",
        r"\\?\UNC\Servidor\Recurso\Privado\a.txt",
        r"\\?\C:\Users\X\.codex\auth.json",
    ];
    assert_eq!(
        rutas.map(|ruta| exclusiones.excluida(Path::new(ruta))),
        [true; 7],
    );
    assert!(!exclusiones.excluida(Path::new(r"\\?\UNC\servidor\recurso\publico\a.txt")));
}

#[test]
fn excluye_dev_vars_sin_configuracion_adicional() {
    let exclusiones = Exclusiones::desde(&[], Path::new("C:/Users/X")).unwrap();
    assert!(exclusiones.excluida(Path::new("C:/repo/.dev.vars")));
}

#[test]
fn usa_patrones_proporcionados() {
    let patrones = [r"~\mis notas\*.txt".to_owned()];
    let exclusiones = Exclusiones::desde(&patrones, Path::new(r"C:\Users\X[1]")).unwrap();

    assert!(exclusiones.excluida(Path::new("c:/users/x[1]/Mis notas/A.TXT")));
    assert!(!exclusiones.excluida(Path::new("c:/users/x1/Mis notas/A.TXT")));
    assert!(!exclusiones.excluida(Path::new("c:/users/x[1]/Mis notas/docs/A.TXT")));
    assert!(!exclusiones.excluida(Path::new("c:/users/x[1]/.env")));
    assert!(Exclusiones::desde(&["[".to_owned()], Path::new("C:/Users/X")).is_err());
}

#[test]
fn recorta_con_marca() {
    assert_eq!(recortar("abcdef", 3), "abc [recortado]");
    assert_eq!(recortar("á🦀z", 2), "á🦀 [recortado]");
    assert_eq!(recortar("á🦀", 2), "á🦀");
    assert_eq!(recortar("a", 0), " [recortado]");
    assert_eq!(recortar("", 0), "");
}

#[test]
fn r6_solo_filtra_key_con_prefijo() {
    let filtro = Filtro::nuevo();
    let falsos_positivos: Vec<_> = [
        "key=lambda x: x[0]",
        r#":key="item.id""#,
        "key={item.id}",
        "Key: contexto",
    ]
    .into_iter()
    .filter(|texto| filtro.filtrar(texto).texto != *texto)
    .collect();
    assert!(falsos_positivos.is_empty(), "{falsos_positivos:?}");
    for texto in [
        "STRIPE_KEY=sk_canario",
        r#"api_key: "canario""#,
        "MY_SERVICE_KEY=canario",
        r#"apiKey = "canario""#,
    ] {
        let filtrado = filtro.filtrar(texto).texto;
        assert!(filtrado.contains("[secreto eliminado: contrasena]"), "{filtrado}");
        assert!(!filtrado.contains("canario"), "{filtrado}");
    }
}

#[test]
fn el_filtro_es_idempotente_en_todos_los_canarios_y_frases_en_espanol() {
    let filtro = Filtro::nuevo();
    for &(canario, _) in CANARIOS {
        let primera = filtro.filtrar(&format!("antes {canario} despues"));
        let segunda = filtro.filtrar(&primera.texto);
        assert_eq!(segunda.texto, primera.texto, "no fue idempotente para {canario}");
        assert!(segunda.eliminados.is_empty(), "volvió a detectar en {canario}: {:?}", segunda.eliminados);
    }
}

#[test]
fn filtra_llave_pgp_basic_en_json_y_formatos_adicionales() {
    let filtro = Filtro::nuevo();
    let casos = [
        (
            "-----BEGIN PGP PRIVATE KEY BLOCK-----\nQ0FOQVJJTw==\n-----END PGP PRIVATE KEY BLOCK-----",
            "llave_privada",
        ),
        (r#"{"Authorization": "Basic dXNlcjpwYXNzd29yZA=="}"#, "contrasena"),
        ("whsec_CANARIOabcdefghij0123", "token_proveedor"),
        ("ya29.CANARIOabcdefghijklmnopqrstuvwxyz", "token_proveedor"),
        ("SG.CANARIOabcdefghij.abcdefghijklmnopqrstuvwxyz0123", "token_proveedor"),
        ("signingKey=canario-firma-123", "contrasena"),
        ("passphrase=canario-frase-123", "contrasena"),
    ];
    for (entrada, tipo) in casos {
        let filtrado = filtro.filtrar(entrada);
        assert!(
            filtrado.texto.contains(&format!("[secreto eliminado: {tipo}]")),
            "{entrada} -> {}",
            filtrado.texto
        );
        assert!(!filtrado.texto.contains("CANARIO") && !filtrado.texto.contains("dXNlcj") && !filtrado.texto.contains("canario-"));
        assert_eq!(filtro.filtrar(&filtrado.texto).texto, filtrado.texto, "idempotencia: {entrada}");
    }
}

#[test]
fn excluye_rutas_con_puntos_y_barras_repetidas() {
    let patrones = ["F:/Orion/admin-output/**".to_owned(), "/srv/app/privado/**".to_owned()];
    let exclusiones = Exclusiones::desde(&patrones, Path::new("C:/Users/X")).unwrap();
    for ruta in [
        "F:/Orion/docs/../admin-output/secreto.md",
        "F:/Orion//admin-output///secreto.md",
        "F:/Orion/./admin-output/secreto.md",
        "/srv/app/docs/../privado/clave.txt",
    ] {
        assert!(exclusiones.excluida(Path::new(ruta)), "{ruta}");
    }
}
