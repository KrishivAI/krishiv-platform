// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The member's engine settings, fail closed (#190 delta review 03272f025 P2 3). Pure: the object, what the API
//! server answered about its `engineConfigRef` ConfigMap and the operator's configuration in, the engine's
//! `--conf KEY=VALUE` arguments or a refusal out.
//!
//! The engine's `server` reads no settings file yet (engine row KB-E1), so the operator reads the ConfigMap (it holds
//! no secret: the settings name the paths of the mounted Secrets) and passes each key as one `--conf` argument. No
//! Pod is made, and the object is `Refused`, when:
//! - the image's engine version is below `engine_min_version`, or its tag is not a version
//!   ([`reason::ENGINE_TOO_OLD`]): an older `server` would refuse or drop settings `platformd` writes;
//! - the ConfigMap is missing or cannot be read ([`reason::ENGINE_CONFIG_MISSING`]); a missing one is looked for
//!   once more first, since `platformd` may write it just after the object;
//! - a key or value cannot travel as one argument, a key is one the operator sets itself, a placeholder has no
//!   value here, or a trust key `platformd` always writes is absent or changed ([`reason::ENGINE_CONFIG_INVALID`]).
//!
//! An engine started without its trust settings would serve with its defaults behind the member's Service, so each
//! of these ends the member before a Pod exists.

use std::collections::BTreeMap;

use krishiv_platform_compute_backend::{CLIENT_CA_PATH, COMPUTE_INTERNAL_URL, MEMBER_TOKEN_PATH};
use krishiv_platform_compute_kubernetes::crd::reason;

use crate::config::{EngineVersion, OperatorConfig};
use crate::pod::paths;

/// The longest key or value passed as one argument.
pub const MAX_ARG_BYTES: usize = 4096;

/// The settings the operator passes itself; the ConfigMap may not name them.
pub const OPERATOR_KEYS: [&str; 3] = [
    "krishiv.server.tls.certFile",
    "krishiv.server.tls.keyFile",
    "krishiv.spill.dir",
];

/// The trust settings `platformd` writes for every member (`Authority::member_trust`), with the value each must
/// have here, after the placeholders are put in.
fn required() -> [(&'static str, String); 2] {
    [
        ("krishiv.auth.clientCertificates", "required".to_owned()),
        (
            "krishiv.auth.clientCa",
            format!("file:{}/{}", paths::IDENTITY, paths::CLIENT_CA_FILE),
        ),
    ]
}

/// What the API server answered to a GET of the object's `engineConfigRef`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Settings {
    /// The ConfigMap's `data`.
    Found(BTreeMap<String, String>),
    /// `404`. `again` is `false` on the first pass that saw it: that pass waits for one more look (the loop
    /// requeues and reads again), the next one refuses.
    Missing {
        /// Whether an earlier pass already saw it missing.
        again: bool,
    },
    /// Any other failure to read it, or a ConfigMap with `binaryData`.
    Unreadable(String),
}

/// Why the object gets no Pod.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The ConfigMap was missing on the first look: look again before refusing.
    LookAgain,
    /// Refuse with this reason word and message.
    Refuse {
        /// A word of [`reason`].
        reason: &'static str,
        /// The condition's message.
        message: String,
    },
}

fn refuse(reason: &'static str, message: String) -> Refusal {
    Refusal::Refuse { reason, message }
}

/// The `--conf` arguments (each `--conf` then `KEY=VALUE`) for `image` under `settings`, in key order.
///
/// # Errors
/// A [`Refusal`]: see the module documentation.
pub fn conf_args(
    image: &str,
    settings: &Settings,
    config: &OperatorConfig,
) -> Result<Vec<String>, Refusal> {
    let min = config.engine_min_version();
    match image_version(image) {
        Some(v) if v >= *min => {}
        Some(v) => {
            return Err(refuse(
                reason::ENGINE_TOO_OLD,
                format!(
                    "the image's engine {v} is older than {min}, the first that takes every setting"
                ),
            ));
        }
        None => {
            return Err(refuse(
                reason::ENGINE_TOO_OLD,
                format!(
                    "the image {image:?} has no version tag, so it cannot be shown to take every setting \
                     (at least {min})"
                ),
            ));
        }
    }
    let data = match settings {
        Settings::Found(data) => data,
        Settings::Missing { again: false } => return Err(Refusal::LookAgain),
        Settings::Missing { again: true } => {
            return Err(refuse(
                reason::ENGINE_CONFIG_MISSING,
                "the engine settings ConfigMap is missing".to_owned(),
            ));
        }
        Settings::Unreadable(why) => {
            return Err(refuse(
                reason::ENGINE_CONFIG_MISSING,
                format!("the engine settings ConfigMap cannot be read: {why}"),
            ));
        }
    };
    let invalid = |message: String| refuse(reason::ENGINE_CONFIG_INVALID, message);
    let client_ca = format!("{}/{}", paths::IDENTITY, paths::CLIENT_CA_FILE);
    let token = format!("{}/{}", paths::MEMBER_TOKEN, paths::TOKEN_FILE);
    let mut args = Vec::with_capacity(data.len() * 2);
    for (key, value) in data {
        if key.is_empty()
            || key.len() > MAX_ARG_BYTES
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-_{}:/".contains(&b))
        {
            return Err(invalid(format!(
                "setting key {:?} is empty, too long or holds a character other than letters, digits and .-_{{}}:/",
                truncate(key)
            )));
        }
        if OPERATOR_KEYS.contains(&key.as_str()) {
            return Err(invalid(format!(
                "setting {key} is the operator's to set, not the ConfigMap's"
            )));
        }
        if value.contains(COMPUTE_INTERNAL_URL) {
            return Err(invalid(format!(
                "setting {key} names the compute-internal URL, which this operator does not have yet"
            )));
        }
        let value = value
            .replace(CLIENT_CA_PATH, &client_ca)
            .replace(MEMBER_TOKEN_PATH, &token);
        if value.len() > MAX_ARG_BYTES || value.contains(['\n', '\r', '\0']) {
            return Err(invalid(format!(
                "setting {key}: its value is over {MAX_ARG_BYTES} bytes or holds a line break or NUL"
            )));
        }
        args.push("--conf".to_owned());
        args.push(format!("{key}={value}"));
    }
    for (key, want) in required() {
        let got = data.get(key).map(|v| {
            v.replace(CLIENT_CA_PATH, &client_ca)
                .replace(MEMBER_TOKEN_PATH, &token)
        });
        if got.as_deref() != Some(want.as_str()) {
            return Err(invalid(format!(
                "trust setting {key} must be {want:?}, found {:?}",
                got.as_deref().map(truncate)
            )));
        }
    }
    Ok(args)
}

/// The version in an image reference's tag (`…/krishiv:0.4.0`, `…/krishiv:v0.4.0-rc1@sha256:…`), if it is one.
#[must_use]
pub fn image_version(image: &str) -> Option<EngineVersion> {
    let name = image.split_once('@').map_or(image, |(n, _)| n);
    let last = name.rsplit('/').next()?;
    let (_, tag) = last.rsplit_once(':')?;
    EngineVersion::parse(tag.strip_prefix('v').unwrap_or(tag))
}

fn truncate(s: &str) -> &str {
    let mut end = s.len().min(64);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    const IMAGE: &str = "registry.example/krishiv:0.4.0";

    fn config() -> Result<OperatorConfig, String> {
        OperatorConfig::parse(
            "[operator]\ninstall_id = \"inst-1\"\nnamespace = \"krishiv-computes\"\n\
             image_prefixes = [\"registry.example/\"]\n\
             operator_image = \"registry.example/operator:1\"\n\
             collector_image = \"registry.example/collector:1\"\n\
             engine_min_version = \"0.4.0\"\n",
        )
        .map_err(|e| e.to_string())
    }

    fn good() -> BTreeMap<String, String> {
        [
            ("krishiv.auth.clientCertificates", "required".to_owned()),
            ("krishiv.auth.clientCa", format!("file:{CLIENT_CA_PATH}")),
            ("krishiv.server.memberId", "mem_0".to_owned()),
            (
                "krishiv.catalog.c.token",
                format!("file:{MEMBER_TOKEN_PATH}"),
            ),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect()
    }

    fn reason_of(r: Result<Vec<String>, Refusal>) -> Result<(&'static str, String), String> {
        match r {
            Err(Refusal::Refuse { reason, message }) => Ok((reason, message)),
            other => Err(format!("not refused: {other:?}")),
        }
    }

    #[test]
    fn good_settings_become_one_conf_each_with_the_pod_paths() -> Result<(), String> {
        let args =
            conf_args(IMAGE, &Settings::Found(good()), &config()?).map_err(|r| format!("{r:?}"))?;
        assert_eq!(
            args,
            [
                "--conf",
                "krishiv.auth.clientCa=file:/var/run/krishiv/identity/client-ca.pem",
                "--conf",
                "krishiv.auth.clientCertificates=required",
                "--conf",
                "krishiv.catalog.c.token=file:/var/run/krishiv/member-token/token",
                "--conf",
                "krishiv.server.memberId=mem_0",
            ]
        );
        Ok(())
    }

    #[test]
    fn an_image_that_cannot_take_the_settings_gets_no_pod() -> Result<(), String> {
        let c = config()?;
        for image in [
            "registry.example/krishiv:0.3.1",
            "registry.example/krishiv:0.4.0-rc1",
            "registry.example/krishiv@sha256:00",
            "registry.example/krishiv:latest",
            "registry.example:5000/krishiv",
        ] {
            let (reason, message) = reason_of(conf_args(image, &Settings::Found(good()), &c))?;
            assert_eq!(reason, reason::ENGINE_TOO_OLD, "{image}: {message}");
        }
        for image in [
            "registry.example/krishiv:0.4.0",
            "registry.example/krishiv:v0.4.1@sha256:00",
            "registry.example:5000/krishiv:1.0.0",
        ] {
            assert!(
                conf_args(image, &Settings::Found(good()), &c).is_ok(),
                "{image}"
            );
        }
        Ok(())
    }

    #[test]
    fn a_missing_configmap_is_looked_for_once_more_then_refused() -> Result<(), String> {
        let c = config()?;
        assert_eq!(
            conf_args(IMAGE, &Settings::Missing { again: false }, &c),
            Err(Refusal::LookAgain)
        );
        let (reason, _) = reason_of(conf_args(IMAGE, &Settings::Missing { again: true }, &c))?;
        assert_eq!(reason, reason::ENGINE_CONFIG_MISSING);
        let (reason, message) = reason_of(conf_args(
            IMAGE,
            &Settings::Unreadable("403".to_owned()),
            &c,
        ))?;
        assert_eq!(reason, reason::ENGINE_CONFIG_MISSING);
        assert!(message.contains("403"), "{message}");
        Ok(())
    }

    /// One change to a good settings map, named for the failure message.
    type Breakage = (&'static str, Box<dyn Fn(&mut BTreeMap<String, String>)>);

    #[test]
    fn settings_that_cannot_travel_or_lack_trust_are_refused() -> Result<(), String> {
        let c = config()?;
        let cases: Vec<Breakage> = vec![
            (
                "line break",
                Box::new(|d| {
                    d.insert("krishiv.a".into(), "x\ny".into());
                }),
            ),
            (
                "NUL",
                Box::new(|d| {
                    d.insert("krishiv.a".into(), "x\0".into());
                }),
            ),
            (
                "long value",
                Box::new(|d| {
                    d.insert("krishiv.a".into(), "x".repeat(MAX_ARG_BYTES + 1));
                }),
            ),
            (
                "key with =",
                Box::new(|d| {
                    d.insert("krishiv.a=b".into(), "x".into());
                }),
            ),
            (
                "key with space",
                Box::new(|d| {
                    d.insert("krishiv a".into(), "x".into());
                }),
            ),
            (
                "operator key",
                Box::new(|d| {
                    d.insert("krishiv.spill.dir".into(), "/tmp".into());
                }),
            ),
            (
                "tls key",
                Box::new(|d| {
                    d.insert("krishiv.server.tls.keyFile".into(), "/k".into());
                }),
            ),
            (
                "compute-internal",
                Box::new(|d| {
                    d.insert("krishiv.a".into(), COMPUTE_INTERNAL_URL.into());
                }),
            ),
            (
                "no clientCa",
                Box::new(|d| {
                    d.remove("krishiv.auth.clientCa");
                }),
            ),
            (
                "other clientCa",
                Box::new(|d| {
                    d.insert("krishiv.auth.clientCa".into(), "file:/tmp/ca.pem".into());
                }),
            ),
            (
                "optional certs",
                Box::new(|d| {
                    d.insert("krishiv.auth.clientCertificates".into(), "optional".into());
                }),
            ),
            (
                "no clientCertificates",
                Box::new(|d| {
                    d.remove("krishiv.auth.clientCertificates");
                }),
            ),
        ];
        for (name, change) in cases {
            let mut data = good();
            change(&mut data);
            let (reason, message) = reason_of(conf_args(IMAGE, &Settings::Found(data), &c))?;
            assert_eq!(reason, reason::ENGINE_CONFIG_INVALID, "{name}: {message}");
        }
        Ok(())
    }
}
