// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The member's engine settings, fail closed. Pure: the object, what the API
//! server answered about its `engineConfigRef` ConfigMap and the operator's configuration in, the engine's
//! `--conf KEY=VALUE` arguments or a refusal out.
//!
//! The engine's `server` reads no settings file yet, so the operator reads the ConfigMap (it holds
//! no secret: the settings name the paths of the mounted Secrets) and passes each setting as one `--conf` argument.
//!
//! **The ConfigMap's shape.** One `data` key, [`ENGINE_CONF_KEY`], whose value is the settings, one `KEY=VALUE` per
//! line (blank lines and lines starting with `#` are skipped; the first `=` ends the key). A setting is not a
//! ConfigMap key of its own: the API server allows only letters, digits, `-`, `_` and `.` there, and the trust
//! settings name `spiffe://` principals (checked on a cluster). This is the form the engine's settings file will
//! read, so mounting the ConfigMap can take over without a second format.
//!
//! No Pod is made, and the object is `Refused`, when:
//! - the image's engine version is below `engine_min_version`, or its tag is not a version
//!   ([`reason::ENGINE_TOO_OLD`]): an older `server` would refuse or drop settings `platformd` writes;
//! - the ConfigMap is missing or cannot be read ([`reason::ENGINE_CONFIG_MISSING`]); a missing one is looked for
//!   once more first, since `platformd` may write it just after the object;
//! - the ConfigMap holds another key, a line has no `=`, a key is set twice, a key or value cannot travel as one
//!   argument (a key must start with a letter, so it is never read as an option), a key is one the operator sets
//!   itself, a key is an authentication setting outside the allowlist (tokens, OIDC, Spark Connect's token and
//!   any family a later engine adds are outside it), a placeholder has no
//!   value here, or a trust key `platformd` always writes is absent or changed ([`reason::ENGINE_CONFIG_INVALID`]).
//!   Client certificates must be `optional`, not `required`: see
//!   [`krishiv_platform_compute_kubernetes::settings`] for why, and why the
//!   authentication settings are then an allowlist.
//!
//! An engine started without its trust settings would serve with its defaults behind the member's Service, so each
//! of these ends the member before a Pod exists.

use std::collections::BTreeMap;

use krishiv_platform_compute_backend::{CLIENT_CA_PATH, COMPUTE_INTERNAL_URL, MEMBER_TOKEN_PATH};
use krishiv_platform_compute_kubernetes::crd::reason;
use krishiv_platform_compute_kubernetes::settings as k8s_settings;

use crate::config::{EngineVersion, OperatorConfig};
use crate::pod::paths;

pub use krishiv_platform_compute_kubernetes::settings::ENGINE_CONF_KEY;

/// The longest key or value passed as one argument.
pub const MAX_ARG_BYTES: usize = 4096;

/// The settings the operator passes itself; the ConfigMap may not name them.
pub const OPERATOR_KEYS: [&str; 4] = [
    "krishiv.server.tls.certFile",
    "krishiv.server.tls.keyFile",
    "krishiv.spill.dir",
    k8s_settings::GROUPS_FILE_SETTING,
];

/// The trust settings `platformd` writes for every member (`Authority::member_trust`), with the value each must
/// have here, after the placeholders are put in.
fn required() -> [(&'static str, String); 2] {
    [
        (
            k8s_settings::CLIENT_CERTIFICATES_KEY,
            k8s_settings::CLIENT_CERTIFICATES.to_owned(),
        ),
        (
            "krishiv.auth.clientCa",
            format!("file:{}/{}", paths::IDENTITY, paths::CLIENT_CA_FILE),
        ),
    ]
}

/// What the API server answered to a GET of the object's `engineConfigRef`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Settings {
    /// The ConfigMap's `data` (see the module documentation for its one key).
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
    let has_groups = data.contains_key(k8s_settings::GROUPS_KEY);
    let data = parse_conf(data).map_err(invalid)?;
    let data = &data;
    let client_ca = format!("{}/{}", paths::IDENTITY, paths::CLIENT_CA_FILE);
    let token = format!("{}/{}", paths::MEMBER_TOKEN, paths::TOKEN_FILE);
    let mut args = Vec::with_capacity(data.len() * 2);
    for (key, value) in data {
        if key.len() > MAX_ARG_BYTES
            || !key.starts_with(|c: char| c.is_ascii_alphabetic())
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-_{}:/".contains(&b))
        {
            return Err(invalid(format!(
                "setting key {:?} does not start with a letter, is too long or holds a character other than \
                 letters, digits and .-_{{}}:/",
                truncate(key)
            )));
        }
        if !k8s_settings::is_allowed_auth_key(key) {
            return Err(invalid(format!(
                "setting {key} is not an authentication setting a member may have: client certificates are \
                 optional on kubernetes (for the kubelet's probe), so only the certificate, principal, role, \
                 impersonation and throttle settings are allowed, never a method that admits a caller without a \
                 certificate"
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
    if has_groups {
        args.push("--conf".to_owned());
        args.push(format!(
            "{}={}/{}",
            k8s_settings::GROUPS_FILE_SETTING,
            paths::GROUPS,
            k8s_settings::GROUPS_KEY
        ));
    }
    Ok(args)
}

/// The settings in the ConfigMap's `data`: the key [`ENGINE_CONF_KEY`], read as `KEY=VALUE` lines, and the
/// resource groups document [`k8s_settings::GROUPS_KEY`], which is not read here.
fn parse_conf(data: &BTreeMap<String, String>) -> Result<BTreeMap<String, String>, String> {
    if let Some(other) = data
        .keys()
        .find(|k| *k != ENGINE_CONF_KEY && *k != k8s_settings::GROUPS_KEY)
    {
        return Err(format!(
            "the settings ConfigMap holds key {:?}; it may hold only {ENGINE_CONF_KEY} and {}",
            truncate(other),
            k8s_settings::GROUPS_KEY
        ));
    }
    let text = data
        .get(ENGINE_CONF_KEY)
        .ok_or_else(|| format!("the settings ConfigMap has no {ENGINE_CONF_KEY}"))?;
    let mut settings = BTreeMap::new();
    for (n, line) in text.split('\n').enumerate() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) = line
            .split_once('=')
            .ok_or_else(|| format!("{ENGINE_CONF_KEY} line {} has no '='", n + 1))?;
        if settings.insert(key.to_owned(), value.to_owned()).is_some() {
            return Err(format!(
                "{ENGINE_CONF_KEY} sets {:?} twice (line {})",
                truncate(key),
                n + 1
            ));
        }
    }
    Ok(settings)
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
            ("krishiv.auth.clientCertificates", "optional".to_owned()),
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

    /// The ConfigMap `platformd` writes for `settings`: one `engine.conf` of `KEY=VALUE` lines.
    fn found(settings: &BTreeMap<String, String>) -> Settings {
        let text: String = settings.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
        Settings::Found([(ENGINE_CONF_KEY.to_owned(), text)].into_iter().collect())
    }

    fn raw(text: &str) -> Settings {
        Settings::Found(
            [(ENGINE_CONF_KEY.to_owned(), text.to_owned())]
                .into_iter()
                .collect(),
        )
    }

    fn reason_of(r: Result<Vec<String>, Refusal>) -> Result<(&'static str, String), String> {
        match r {
            Err(Refusal::Refuse { reason, message }) => Ok((reason, message)),
            other => Err(format!("not refused: {other:?}")),
        }
    }

    #[test]
    fn good_settings_become_one_conf_each_with_the_pod_paths() -> Result<(), String> {
        let args = conf_args(IMAGE, &found(&good()), &config()?).map_err(|r| format!("{r:?}"))?;
        assert_eq!(
            args,
            [
                "--conf",
                "krishiv.auth.clientCa=file:/var/run/krishiv/identity/client-ca.pem",
                "--conf",
                "krishiv.auth.clientCertificates=optional",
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
            let (reason, message) = reason_of(conf_args(image, &found(&good()), &c))?;
            assert_eq!(reason, reason::ENGINE_TOO_OLD, "{image}: {message}");
        }
        for image in [
            "registry.example/krishiv:0.4.0",
            "registry.example/krishiv:v0.4.1@sha256:00",
            "registry.example:5000/krishiv:1.0.0",
        ] {
            assert!(conf_args(image, &found(&good()), &c).is_ok(), "{image}");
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
                "required certs (the kubelet's probe would fail)",
                Box::new(|d| {
                    d.insert("krishiv.auth.clientCertificates".into(), "required".into());
                }),
            ),
            (
                "token",
                Box::new(|d| {
                    d.insert("krishiv.auth.tokens.ci.hash".into(), "x".into());
                }),
            ),
            (
                "oidc",
                Box::new(|d| {
                    d.insert("krishiv.auth.oidc.issuer".into(), "https://idp".into());
                }),
            ),
            (
                "an auth family a later engine might add",
                Box::new(|d| {
                    d.insert("krishiv.auth.saml.idp".into(), "https://idp".into());
                }),
            ),
            (
                "spark token",
                Box::new(|d| {
                    d.insert("spark.connect.authenticate.token".into(), "x".into());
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
            let (reason, message) = reason_of(conf_args(IMAGE, &found(&data), &c))?;
            assert_eq!(reason, reason::ENGINE_CONFIG_INVALID, "{name}: {message}");
        }
        Ok(())
    }

    #[test]
    fn the_configmap_is_one_engine_conf_of_lines() -> Result<(), String> {
        let c = config()?;
        let base: String = good().iter().map(|(k, v)| format!("{k}={v}\n")).collect();
        let args = conf_args(IMAGE, &raw(&format!("# from platformd\n\n{base}\n")), &c)
            .map_err(|r| format!("{r:?}"))?;
        assert_eq!(args.len(), 8);
        let value_with_eq = conf_args(IMAGE, &raw(&format!("{base}krishiv.a=b=c\n")), &c)
            .map_err(|r| format!("{r:?}"))?;
        assert!(value_with_eq.contains(&"krishiv.a=b=c".to_owned()));
        let mut two_keys = BTreeMap::new();
        two_keys.insert(ENGINE_CONF_KEY.to_owned(), base.clone());
        two_keys.insert("krishiv.a".to_owned(), "x".to_owned());
        for (name, settings) in [
            ("no engine.conf", Settings::Found(BTreeMap::new())),
            ("another key", Settings::Found(two_keys)),
            ("no =", raw(&format!("{base}krishiv.a\n"))),
            (
                "set twice",
                raw(&format!("{base}krishiv.server.memberId=m2\n")),
            ),
            ("option-like key", raw(&format!("{base}-x=1\n"))),
            ("digit first", raw(&format!("{base}1x=1\n"))),
            ("CRLF", raw(&base.replace('\n', "\r\n"))),
        ] {
            let (reason, message) = reason_of(conf_args(IMAGE, &settings, &c))?;
            assert_eq!(reason, reason::ENGINE_CONFIG_INVALID, "{name}: {message}");
        }
        Ok(())
    }

    #[test]
    fn a_resource_groups_document_adds_one_conf_for_its_file_and_no_other_key_is_taken()
    -> Result<(), String> {
        let c = config()?;
        let base: String = good().iter().map(|(k, v)| format!("{k}={v}\n")).collect();
        let with = |extra: &[(&str, &str)]| {
            let mut data = BTreeMap::from([(ENGINE_CONF_KEY.to_owned(), base.clone())]);
            data.extend(
                extra
                    .iter()
                    .map(|(k, v)| ((*k).to_owned(), (*v).to_owned())),
            );
            Settings::Found(data)
        };
        let none = conf_args(IMAGE, &with(&[]), &c).map_err(|r| format!("{r:?}"))?;
        assert!(!none.iter().any(|a| a.contains("resourceGroups")));
        let some = conf_args(IMAGE, &with(&[("resource-groups.json", "{}")]), &c)
            .map_err(|r| format!("{r:?}"))?;
        assert_eq!(some.len(), none.len() + 2);
        assert_eq!(
            &some[some.len() - 2..],
            [
                "--conf",
                "krishiv.workload.resourceGroups.file=/var/run/krishiv/groups/resource-groups.json"
            ]
        );
        // The ConfigMap may not set the file itself, and no third key is taken.
        let own = format!("{base}krishiv.workload.resourceGroups.file=/x\n");
        let data = Settings::Found(BTreeMap::from([(ENGINE_CONF_KEY.to_owned(), own)]));
        assert_eq!(
            reason_of(conf_args(IMAGE, &data, &c))?.0,
            reason::ENGINE_CONFIG_INVALID
        );
        let third = with(&[("resource-groups.json", "{}"), ("other", "x")]);
        assert_eq!(
            reason_of(conf_args(IMAGE, &third, &c))?.0,
            reason::ENGINE_CONFIG_INVALID
        );
        Ok(())
    }

    /// The exact settings `platformd` gives every member (`Authority::member_trust`), `spiffe://` keys included,
    /// pass through `engine.conf` as one `--conf` each.
    #[test]
    fn the_member_trust_platformd_writes_passes() -> Result<(), String> {
        use krishiv_platform_identity::authority::AdminTrust;

        let authority = krishiv_platform_identity::authority::Authority::create(
            "inst-1",
            std::time::SystemTime::now(),
        )
        .map_err(|e| e.to_string())?;
        for admin in [AdminTrust::Both, AdminTrust::Manager] {
            let trust = authority.member_trust(admin);
            assert!(trust.settings.iter().any(|(k, _)| k.contains("spiffe://")));
            assert!(
                trust
                    .settings
                    .contains(&("krishiv.flightSql.enabled".to_owned(), "false".to_owned()))
            );
            let text = k8s_settings::engine_conf(&trust.settings);
            let args = conf_args(IMAGE, &raw(&text), &config()?).map_err(|r| format!("{r:?}"))?;
            assert_eq!(args.len(), trust.settings.len() * 2);
            for (k, v) in &trust.settings {
                // `engine_conf` makes the client certificate optional in a Pod and `conf_args` writes the trust
                // anchor's path; the rest is as given.
                let v = if k == k8s_settings::CLIENT_CERTIFICATES_KEY {
                    k8s_settings::CLIENT_CERTIFICATES.to_owned()
                } else {
                    let client_ca = format!("{}/{}", paths::IDENTITY, paths::CLIENT_CA_FILE);
                    v.replace(CLIENT_CA_PATH, &client_ca)
                };
                assert!(args.contains(&format!("{k}={v}")), "{k}={v} missing");
            }
        }
        Ok(())
    }
}
