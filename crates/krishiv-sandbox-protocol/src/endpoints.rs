// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
//! `endpoints.json` of the identity directory: where the sandbox's code finds the services it may use.
//!
//! The sandbox manager writes it, again at each renewal; the agent sets variables from it for every process it
//! starts, and the client libraries read it before those variables. An empty list says "this sandbox has no
//! endpoints", which is not the same as no file.

use serde::{Deserialize, Serialize};

/// The version of the format that [`Endpoints::encode`] writes.
const VERSION: u16 = 1;

/// The services of one sandbox.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Endpoints(Vec<ServiceEndpoint>);

/// Where one service is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceEndpoint {
    /// The service.
    pub kind: ServiceKind,
    /// Its address, in the form the service's clients take. It holds no secret.
    pub url: String,
}

/// A service a sandbox's code may use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceKind {
    /// Spark Connect of the sandbox's compute.
    Connect,
    /// Flight SQL of the sandbox's compute.
    FlightSql,
    /// The gateway.
    Gateway,
    /// The front of the apps.
    Apps,
    /// The tracking server.
    Tracking,
    /// A service that this version does not know. Never written.
    #[serde(other, skip_serializing)]
    Unknown,
}

impl ServiceKind {
    /// The variables that say where a service is.
    pub const VARIABLES: [&str; 4] = [
        "SPARK_REMOTE",
        "KRISHIV_FLIGHT_SQL_URI",
        "KRISHIV_GATEWAY_URL",
        "KRISHIV_APPS_URL",
    ];

    /// The variable with this service's address, one of [`Self::VARIABLES`]. The clients of a service without one
    /// read the file.
    #[must_use]
    pub const fn variable(self) -> Option<&'static str> {
        let [connect, flight_sql, gateway, apps] = Self::VARIABLES;
        match self {
            Self::Connect => Some(connect),
            Self::FlightSql => Some(flight_sql),
            Self::Gateway => Some(gateway),
            Self::Apps => Some(apps),
            Self::Tracking | Self::Unknown => None,
        }
    }
}

/// Why endpoints are not valid. The text does not repeat the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum EndpointsError {
    /// Not JSON of this format.
    #[error("the endpoints are not in the format of endpoints.json")]
    Malformed,
    /// Written by something newer, with another meaning.
    #[error("the endpoints have version {0}, which is not known here")]
    Version(u16),
    /// Two addresses for one service.
    #[error("a service has two endpoints")]
    Twice,
    /// An address that no client and no variable can take.
    #[error("an endpoint's address is empty, or has a space or a control character")]
    Address,
}

#[derive(Serialize, Deserialize)]
struct File<L> {
    version: u16,
    endpoints: L,
}

impl Endpoints {
    /// These services, each at most once.
    ///
    /// # Errors
    /// A service twice, or an address that is none.
    pub fn new(list: Vec<ServiceEndpoint>) -> Result<Self, EndpointsError> {
        let mut seen = Vec::new();
        // A service that is not known here is left out, whatever its address.
        let known = |e: &ServiceEndpoint| e.kind != ServiceKind::Unknown;
        for endpoint in list.iter().filter(|e| known(e)) {
            if endpoint.url.is_empty()
                || endpoint
                    .url
                    .contains(|c: char| c.is_whitespace() || c.is_control())
            {
                return Err(EndpointsError::Address);
            }
            if seen.contains(&endpoint.kind) {
                return Err(EndpointsError::Twice);
            }
            seen.push(endpoint.kind);
        }
        Ok(Self(list.into_iter().filter(known).collect()))
    }

    /// The services.
    #[must_use]
    pub fn list(&self) -> &[ServiceEndpoint] {
        &self.0
    }

    /// The file's text.
    ///
    /// # Errors
    /// None that a valid list has: serialization itself failed.
    pub fn encode(&self) -> Result<String, EndpointsError> {
        serde_json::to_string(&File {
            version: VERSION,
            endpoints: &self.0,
        })
        .map_err(|_| EndpointsError::Malformed)
    }

    /// Reads the file's text. Services and fields that this version does not know are left out.
    ///
    /// # Errors
    /// Any of [`EndpointsError`].
    pub fn decode(text: &str) -> Result<Self, EndpointsError> {
        // The version first: another one may have another list.
        let file: File<serde_json::Value> =
            serde_json::from_str(text).map_err(|_| EndpointsError::Malformed)?;
        if file.version != VERSION {
            return Err(EndpointsError::Version(file.version));
        }
        Self::new(serde_json::from_value(file.endpoints).map_err(|_| EndpointsError::Malformed)?)
    }

    /// Every variable that says where a service is, with its value here. `None` is a service this sandbox does not
    /// have, whose variable must not be set.
    pub fn variables(&self) -> impl Iterator<Item = (&'static str, Option<&str>)> {
        ServiceKind::VARIABLES.into_iter().map(|name| {
            let endpoint = self.0.iter().find(|e| e.kind.variable() == Some(name));
            (name, endpoint.map(|e| e.url.as_str()))
        })
    }
}

#[cfg(test)]
mod tests {
    #![expect(clippy::unwrap_used, reason = "test code")]

    use super::*;

    fn at(kind: ServiceKind, url: &str) -> ServiceEndpoint {
        ServiceEndpoint {
            kind,
            url: url.to_owned(),
        }
    }

    #[test]
    fn the_format_is_fixed() {
        let endpoints = Endpoints::new(vec![
            at(ServiceKind::Connect, "sc://router:8443"),
            at(ServiceKind::FlightSql, "grpc://router:8444"),
            at(ServiceKind::Tracking, "https://tracking:5000"),
        ])
        .unwrap();
        let text = concat!(
            r#"{"version":1,"endpoints":[{"kind":"connect","url":"sc://router:8443"},"#,
            r#"{"kind":"flight_sql","url":"grpc://router:8444"},"#,
            r#"{"kind":"tracking","url":"https://tracking:5000"}]}"#
        );
        assert_eq!(endpoints.encode().unwrap(), text);
        assert_eq!(Endpoints::decode(text), Ok(endpoints.clone()));
        assert_eq!(
            endpoints.variables().collect::<Vec<_>>(),
            [
                ("SPARK_REMOTE", Some("sc://router:8443")),
                ("KRISHIV_FLIGHT_SQL_URI", Some("grpc://router:8444")),
                ("KRISHIV_GATEWAY_URL", None),
                ("KRISHIV_APPS_URL", None),
            ]
        );
    }

    #[test]
    fn what_a_newer_manager_adds_is_left_out() {
        let text = r#"{"version":1,"more":1,"endpoints":[{"kind":"lake","url":"a","x":2},{"kind":"lake","url":""},
            {"kind":"apps","url":"https://apps:9"}]}"#;
        let known = Endpoints::new(vec![at(ServiceKind::Apps, "https://apps:9")]);
        assert_eq!(Endpoints::decode(text), known);
        assert_eq!(
            Endpoints::decode(r#"{"version":2,"endpoints":{}}"#),
            Err(EndpointsError::Version(2))
        );
    }

    #[test]
    fn an_empty_list_is_a_valid_file() {
        let text = Endpoints::default().encode().unwrap();
        assert_eq!(text, r#"{"version":1,"endpoints":[]}"#);
        let none = Endpoints::decode(&text).unwrap();
        assert!(none.variables().all(|(_, value)| value.is_none()));
    }

    #[test]
    fn what_is_not_valid_is_refused() {
        for text in [
            "",
            "[]",
            "{}",
            r#"{"version":1}"#,
            r#"{"version":1,"endpoints":[1]}"#,
        ] {
            assert_eq!(
                Endpoints::decode(text),
                Err(EndpointsError::Malformed),
                "{text}"
            );
        }
        for url in ["", "sc://a b", "sc://a\0", "sc://a\n"] {
            let list = vec![at(ServiceKind::Connect, url)];
            assert_eq!(
                Endpoints::new(list),
                Err(EndpointsError::Address),
                "{url:?}"
            );
        }
        let twice = vec![at(ServiceKind::Apps, "a"), at(ServiceKind::Apps, "b")];
        assert_eq!(Endpoints::new(twice), Err(EndpointsError::Twice));
    }
}
