use std::collections::HashMap;
use std::path::PathBuf;

use chispa::isolate::InvokeError;
use chispa::isolate::InvokeRequest;
use chispa::isolate::Isolate;

const MEMORY_MB: u64 = 256;

fn tmp_dir(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name)
}

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

#[tokio::test]
async fn serves_json_with_env_and_hides_internals() {
    for use_snapshot in [true, false] {
        let mut isolate = Isolate::new(use_snapshot, MEMORY_MB);
        let env = HashMap::from([("X".to_string(), "hola".to_string())]);
        isolate
            .bind(
                ("p", "f"),
                &fixture("env_json"),
                "index.ts",
                env,
                tmp_dir("isolate-env"),
            )
            .await
            .unwrap();
        let response = isolate
            .invoke(InvokeRequest {
                method: "GET".into(),
                url: "http://localhost/p/f".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.body, br#"{"ok":true,"env":"hola"}"#);
        let internals = response
            .headers
            .iter()
            .find(|(name, _)| name == "x-internals")
            .map(|(_, value)| value.as_str());
        assert_eq!(
            internals,
            Some("undefined,undefined"),
            "snapshot={use_snapshot}"
        );
        let uuid = response
            .headers
            .iter()
            .find(|(name, _)| name == "x-uuid")
            .map(|(_, value)| value.as_str())
            .unwrap();
        assert_eq!(uuid::Uuid::parse_str(uuid).unwrap().get_version_num(), 4);
    }
}

#[tokio::test]
async fn module_without_serve_is_boot_error() {
    let mut isolate = Isolate::new(true, MEMORY_MB);
    let err = isolate
        .bind(
            ("p", "f"),
            &fixture("no_serve"),
            "index.ts",
            HashMap::new(),
            tmp_dir("isolate-boot"),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, InvokeError::Boot(_)), "{err}");
    assert_eq!(err.outcome(), "boot_error");
}

#[tokio::test]
async fn import_outside_function_dir_fails() {
    let mut isolate = Isolate::new(true, MEMORY_MB);
    let err = isolate
        .bind(
            ("p", "f"),
            &fixture("escape/inner"),
            "index.ts",
            HashMap::new(),
            tmp_dir("isolate-escape"),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, InvokeError::Boot(_)), "{err}");
    assert!(err.to_string().contains("../fuera.ts"), "{err}");
}
