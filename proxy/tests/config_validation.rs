//! Shared config fixtures exercised through the public validation API.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use proxyma_proxy::config::validate_envelope_bytes;
use proxyma_proxy::upstream_policy::{UpstreamPolicy, UpstreamPolicyConfig};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct ExpectedFile {
    errors: Vec<ExpectedError>,
}

#[derive(Debug, Deserialize)]
struct ExpectedError {
    path: String,
    message: String,
}

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/config")
}

fn policy() -> UpstreamPolicy {
    UpstreamPolicy::new(UpstreamPolicyConfig {
        allow_private_upstreams: true,
        rewrite_localhost: true,
        host_gateway: "host.docker.internal".into(),
        upstream_deny: vec!["backend:8080".into()],
        listen_addr: "0.0.0.0:8080".parse().unwrap(),
    })
    .unwrap()
}

fn json_files_in(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .is_some_and(|extension| extension == "json")
                && !path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.ends_with(".expected.json"))
        })
        .collect();
    files.sort();
    files
}

#[test]
fn valid_fixtures_pass_schema_and_semantic_checks() {
    let files = json_files_in(&fixtures_dir().join("valid"));
    assert!(
        files
            .iter()
            .any(|path| path.file_name().unwrap() == "minimal.json"),
        "minimal valid fixture must exist"
    );

    let policy = policy();
    for path in files {
        let bytes = fs::read(&path).unwrap();
        let result = validate_envelope_bytes(&bytes, 1_048_576, &policy);
        assert!(
            result.is_ok(),
            "expected {} to be valid, got {:?}",
            path.display(),
            result.err()
        );
    }
}

#[test]
fn invalid_fixtures_fail_with_expected_pointers() {
    let files = json_files_in(&fixtures_dir().join("invalid"));
    assert!(!files.is_empty(), "invalid fixtures must exist");

    let policy = policy();
    for path in files {
        let bytes = fs::read(&path).unwrap();
        let failure = validate_envelope_bytes(&bytes, 1_048_576, &policy)
            .expect_err(&format!("expected {} to be rejected", path.display()));

        let expected_path = path.with_file_name(format!(
            "{}.expected.json",
            path.file_stem().unwrap().to_str().unwrap()
        ));
        let expected: ExpectedFile =
            serde_json::from_slice(&fs::read(&expected_path).unwrap()).unwrap();

        let mut actual_by_path: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for error in &failure.errors {
            actual_by_path
                .entry(&error.path)
                .or_default()
                .push(&error.message);
        }

        let mut expected_paths: Vec<&str> =
            expected.errors.iter().map(|e| e.path.as_str()).collect();
        expected_paths.sort_unstable();
        let actual_paths: Vec<&str> = actual_by_path.keys().copied().collect();
        assert_eq!(actual_paths, expected_paths, "paths for {}", path.display());

        for expected_error in &expected.errors {
            let messages = actual_by_path
                .get(expected_error.path.as_str())
                .expect("path was asserted above");
            assert!(
                messages
                    .iter()
                    .any(|message| message.contains(&expected_error.message)),
                "{} error at {} should contain {:?}, got {:?}",
                path.display(),
                expected_error.path,
                expected_error.message,
                messages
            );
        }

        assert_eq!(
            failure.errors.len(),
            expected.errors.len(),
            "error count for {}",
            path.display()
        );
    }
}
