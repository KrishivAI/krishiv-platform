// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The object store's settings: all three or none, the endpoint and bucket forms, and the credentials file as
//! `install.sh` writes it; no message quotes the secret.

use std::collections::BTreeMap;
use std::error::Error;
use std::path::PathBuf;

use platformd::object_store::{
    BUCKET, CREDENTIALS_FILE, DEFAULT_REGION, ObjectStoreConfig, REGION, URL,
};
use platformd::serve::ServeError;

type TestResult = Result<(), Box<dyn Error>>;

const SECRET: &str = "s3cr3t-Value";

/// A file in a fresh temporary folder holding `text`.
fn file(name: &str, text: &str) -> Result<PathBuf, Box<dyn Error>> {
    let dir = std::env::temp_dir().join(format!("platformd-os-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(name);
    std::fs::write(&path, text)?;
    Ok(path)
}

fn good_credentials() -> Result<PathBuf, Box<dyn Error>> {
    file(
        "object_store",
        &format!("{{\"access_key_id\":\"krishiv\",\"secret_access_key\":\"{SECRET}\"}}\n"),
    )
}

fn read(vars: &BTreeMap<&str, String>) -> Result<Option<ObjectStoreConfig>, ServeError> {
    ObjectStoreConfig::from_vars(|name| vars.get(name).cloned())
}

fn compose(creds: &std::path::Path) -> BTreeMap<&'static str, String> {
    BTreeMap::from([
        (URL, "http://minio:9000".to_owned()),
        (BUCKET, "krishiv".to_owned()),
        (CREDENTIALS_FILE, creds.display().to_string()),
    ])
}

fn refusal(
    result: Result<Option<ObjectStoreConfig>, ServeError>,
) -> Result<String, Box<dyn Error>> {
    match result {
        Err(ServeError::Config(text)) => {
            assert!(
                !text.contains(SECRET),
                "the message quotes the secret: {text}"
            );
            Ok(text)
        }
        other => Err(format!("not refused: {other:?}").into()),
    }
}

#[test]
fn none_set_is_no_object_store() -> TestResult {
    assert_eq!(read(&BTreeMap::new())?, None);
    Ok(())
}

#[test]
fn the_compose_settings_are_read() -> TestResult {
    let creds = good_credentials()?;
    let config = read(&compose(&creds))?.ok_or("no store")?;
    assert_eq!(config.endpoint, "http://minio:9000");
    assert_eq!(config.bucket, "krishiv");
    assert_eq!(config.region, DEFAULT_REGION);
    assert_eq!(config.access_key_id, "krishiv");
    assert_eq!(config.secret_access_key, SECRET);
    let shown = format!("{config:?}");
    assert!(
        !shown.contains(SECRET) && !shown.contains("access_key"),
        "{shown}"
    );

    let mut vars = compose(&creds);
    vars.insert(URL, "https://s3.eu-west-1.amazonaws.com/".to_owned());
    vars.insert(REGION, "eu-west-1".to_owned());
    let config = read(&vars)?.ok_or("no store")?;
    assert_eq!(config.endpoint, "https://s3.eu-west-1.amazonaws.com");
    assert_eq!(config.region, "eu-west-1");
    Ok(())
}

#[test]
fn one_set_needs_all_three() -> TestResult {
    let creds = good_credentials()?;
    for missing in [URL, BUCKET, CREDENTIALS_FILE] {
        let mut vars = compose(&creds);
        vars.remove(missing);
        let text = refusal(read(&vars))?;
        assert!(text.starts_with(&format!("{missing} is not set")), "{text}");
    }
    Ok(())
}

#[test]
fn a_malformed_endpoint_bucket_or_region_is_refused() -> TestResult {
    let creds = good_credentials()?;
    for (name, value) in [
        (URL, "minio:9000"),
        (URL, "s3://minio:9000"),
        (URL, "http://"),
        (URL, "http://minio:9000/krishiv"),
        (URL, "http://user@minio:9000"),
        (URL, "http://minio:9000?x"),
        (BUCKET, "ab"),
        (BUCKET, "Krishiv"),
        (BUCKET, "kri_shiv"),
        (REGION, ""),
    ] {
        let mut vars = compose(&creds);
        vars.insert(name, value.to_owned());
        let text = refusal(read(&vars))?;
        assert!(text.starts_with(name), "{name}={value}: {text}");
    }
    Ok(())
}

#[test]
fn a_bad_credentials_file_is_refused_without_its_content() -> TestResult {
    let missing = std::env::temp_dir().join(format!("platformd-os-{}", uuid::Uuid::new_v4()));
    let text = refusal(read(&compose(&missing)))?;
    assert!(text.contains("cannot read"), "{text}");
    for content in [
        format!("access_key_id=krishiv secret={SECRET}"),
        format!("[\"krishiv\",\"{SECRET}\"]"),
        format!("{{\"secret_access_key\":\"{SECRET}\"}}"),
        format!("{{\"access_key_id\":\"\",\"secret_access_key\":\"{SECRET}\"}}"),
        format!("{{\"access_key_id\":1,\"secret_access_key\":\"{SECRET}\"}}"),
        format!(
            "{{\"access_key_id\":\"k\",\"secret_access_key\":\"{SECRET}\",\"session_token\":\"t\"}}"
        ),
    ] {
        let path = file("object_store", &content)?;
        let text = refusal(read(&compose(&path)))?;
        assert!(text.starts_with(CREDENTIALS_FILE), "{content}: {text}");
    }
    Ok(())
}
