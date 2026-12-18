// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The object store's settings: all three or none, the endpoint and bucket forms, and the credentials file as
//! `install.sh` writes it; no message quotes the secret.

use std::collections::BTreeMap;
use std::error::Error;
use std::path::PathBuf;

use platformd::object_store::{
    BUCKET, CREDENTIALS_FILE, DEFAULT_REGION, MAKE_BUCKET, ObjectStoreConfig, PUBLIC_URL, REGION,
    URL,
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
fn the_public_address_is_read_as_the_endpoint_is() -> TestResult {
    let creds = good_credentials()?;
    let mut vars = compose(&creds);
    let config = read(&vars)?.ok_or("no store")?;
    assert_eq!(config.public_endpoint, None);
    vars.insert(PUBLIC_URL, "https://files.example.com:9443/".to_owned());
    let config = read(&vars)?.ok_or("no store")?;
    assert_eq!(config.endpoint, "http://minio:9000");
    assert_eq!(
        config.public_endpoint.as_deref(),
        Some("https://files.example.com:9443")
    );
    vars.insert(PUBLIC_URL, "http://[::1]:9000".to_owned());
    let config = read(&vars)?.ok_or("no store")?;
    assert_eq!(config.public_endpoint.as_deref(), Some("http://[::1]:9000"));
    // Nothing that could end a directive of the console's policy header or add a source to it.
    for bad in [
        "",
        "files.example.com",
        "https://a;b",
        "https://a,b",
        "https://*",
        "https://a b",
        "https://a/b",
    ] {
        vars.insert(PUBLIC_URL, bad.to_owned());
        let text = refusal(read(&vars))?;
        assert!(text.starts_with(PUBLIC_URL), "{text}");
    }
    Ok(())
}

#[test]
fn people_get_only_an_address_they_can_reach() -> TestResult {
    const HERE: &str = "http://localhost:8470";
    const AWAY: &str = "https://console.example.com";
    const S3: &str = "https://s3.eu-west-1.amazonaws.com";
    const MINIO: &str = "http://minio:9000";
    const LOCAL: &str = "http://localhost:8473";
    let creds = good_credentials()?;
    // The endpoint, the public address as set, the console's origin, and what URLs are signed for.
    for (url, public, console, want) in [
        // A name of the install's own network, and nothing set: no address, wherever the console is.
        (MINIO, None, HERE, None),
        (MINIO, None, AWAY, None),
        ("http://minio.krishiv.svc:9000", None, AWAY, None),
        ("http://minio.krishiv.svc.cluster.local", None, AWAY, None),
        ("http://host.docker.internal:9000", None, HERE, None),
        // An address anyone resolves needs no second one.
        (S3, None, AWAY, Some(S3)),
        (
            "http://10.0.0.5:9000",
            None,
            AWAY,
            Some("http://10.0.0.5:9000"),
        ),
        // Loopback serves the machine itself only, also when it is set.
        (
            "http://127.0.0.1:9000",
            None,
            HERE,
            Some("http://127.0.0.1:9000"),
        ),
        ("http://127.0.0.1:9000", None, AWAY, None),
        ("http://[::1]:9000", None, AWAY, None),
        ("http://[::ffff:127.0.0.1]:9000", None, AWAY, None),
        ("http://0.0.0.0:9000", None, AWAY, None),
        (MINIO, Some(LOCAL), HERE, Some(LOCAL)),
        (MINIO, Some(LOCAL), "http://[::1]:8470", Some(LOCAL)),
        (MINIO, Some(LOCAL), AWAY, None),
        // A name that is set is taken as it is: an office network may have names without a dot.
        (MINIO, Some("https://files"), AWAY, Some("https://files")),
    ] {
        let mut vars = compose(&creds);
        vars.insert(URL, url.to_owned());
        if let Some(public) = public {
            vars.insert(PUBLIC_URL, public.to_owned());
        }
        let config = read(&vars)?.ok_or("no store")?;
        assert_eq!(
            config.public_address(console),
            want,
            "{url} {public:?} {console}"
        );
    }
    Ok(())
}

#[test]
fn the_bucket_is_made_only_where_the_install_says_so() -> TestResult {
    let creds = good_credentials()?;
    let mut vars = compose(&creds);
    assert!(!read(&vars)?.ok_or("no store")?.make_bucket);
    for (text, want) in [("true", true), ("false", false)] {
        vars.insert(MAKE_BUCKET, text.to_owned());
        assert_eq!(read(&vars)?.ok_or("no store")?.make_bucket, want);
    }
    for bad in ["", "1", "yes", "TRUE"] {
        vars.insert(MAKE_BUCKET, bad.to_owned());
        let text = refusal(read(&vars))?;
        assert!(text.starts_with(MAKE_BUCKET), "{text}");
    }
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
