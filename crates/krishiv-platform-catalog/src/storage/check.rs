// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the fields of a storage credential and of an external location take.

use krishiv_platform_types::{ApiError, FieldProblem};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::location::{Location, LocationError, check_external};
use crate::names::{Name, NameLevel};

/// The one cloud there is.
pub const AWS: &str = "aws";

/// The most bytes of an address: more than S3 allows a key would not fit the table's index.
const MAX_URL: usize = 1024;

/// The most characters of a role's path and name together, as AWS has them.
const MAX_ROLE_PATH: usize = 512 + 64;

/// The cloud identity that a storage credential names. It holds no key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct StorageIdentity {
    /// The ARN of the AWS role that reaches the storage: `arn:aws:iam::123456789012:role/lake-reader`.
    pub role_arn: String,
}

fn problem(field: &str, problem: impl Into<String>) -> FieldProblem {
    FieldProblem {
        field: field.to_owned(),
        problem: problem.into(),
    }
}

fn refused(problems: Vec<FieldProblem>) -> ApiError {
    ApiError::invalid_fields("The request has a field that cannot be used.", problems)
}

fn named(name: &str, problems: &mut Vec<FieldProblem>) -> Option<Name> {
    Name::new(NameLevel::Object, name)
        .map_err(|e| problems.push(problem("name", e.to_string())))
        .ok()
}

/// Whether the text is the ARN of an IAM role.
fn is_role_arn(text: &str) -> bool {
    let parts: Vec<&str> = text.splitn(6, ':').collect();
    let [arn, partition, service, region, account, resource] = parts[..] else {
        return false;
    };
    let Some(path) = resource.strip_prefix("role/") else {
        return false;
    };
    arn == "arn"
        && ["aws", "aws-cn", "aws-us-gov"].contains(&partition)
        && service == "iam"
        && region.is_empty()
        && account.len() == 12
        && account.bytes().all(|b| b.is_ascii_digit())
        && path.len() <= MAX_ROLE_PATH
        && path.split('/').all(|part| !part.is_empty())
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_+=,.@/-".contains(&b))
}

/// The checked parts of a storage credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckedCredential {
    /// The name, as written, and its key.
    pub name: Name,
    /// The cloud.
    pub cloud: String,
    /// The identity.
    pub identity: StorageIdentity,
}

/// A storage credential, checked.
///
/// # Errors
/// `400` with every field that cannot be used.
pub fn credential(
    name: &str,
    cloud: &str,
    identity: StorageIdentity,
) -> Result<CheckedCredential, ApiError> {
    let mut problems = Vec::new();
    let name = named(name, &mut problems);
    if cloud != AWS {
        problems.push(problem("cloud", "It must be `aws`."));
    }
    if !is_role_arn(&identity.role_arn) {
        problems.push(problem(
            "identity.role_arn",
            "It must be the ARN of an AWS role, such as `arn:aws:iam::123456789012:role/lake-reader`.",
        ));
    }
    match name {
        Some(name) if problems.is_empty() => Ok(CheckedCredential {
            name,
            cloud: cloud.to_owned(),
            identity,
        }),
        _ => Err(refused(problems)),
    }
}

/// The address of an external location in its one form: on S3, and apart from the managed files in `lake`.
fn address(
    lake: Option<&Location>,
    url: &str,
) -> Result<Location, (FieldProblem, Option<&'static str>)> {
    let refuse = |text: String| (problem("url", text), None);
    if url.len() > MAX_URL {
        return Err(refuse(format!("It must have at most {MAX_URL} bytes.")));
    }
    let location = Location::parse(url).map_err(|e| refuse(e.to_string()))?;
    // Before the lake is compared: a `file` address would name a folder of the platform's own host.
    if !location.as_str().starts_with("s3://") {
        return Err(refuse("It must start with `s3://`.".to_owned()));
    }
    let Some(lake) = lake else {
        return Ok(location);
    };
    check_external(lake, url).map_err(|e| {
        let text = match &e {
            LocationError::ManagedNotAllowed { .. } => {
                "It touches the storage that the platform manages.".to_owned()
            }
            LocationError::Invalid { .. } => e.to_string(),
        };
        (problem("url", text), e.error_class())
    })
}

/// The checked parts of an external location that need no database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckedLocation {
    /// The name, as written, and its key.
    pub name: Name,
    /// The address.
    pub url: Location,
}

/// An external location's name and address, checked.
///
/// # Errors
/// `400` with every field that cannot be used, and with the class of an address in the managed storage.
pub fn location(
    lake: Option<&Location>,
    name: &str,
    url: &str,
) -> Result<CheckedLocation, ApiError> {
    let mut problems = Vec::new();
    let name = named(name, &mut problems);
    let mut class = None;
    let url = match address(lake, url) {
        Ok(url) => Some(url),
        Err((problem, of)) => {
            problems.push(problem);
            class = of;
            None
        }
    };
    if let (Some(name), Some(url)) = (name, url) {
        return Ok(CheckedLocation { name, url });
    }
    let error = refused(problems);
    Err(match class {
        Some(class) => error.with_class(class, None),
        None => error,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use krishiv_platform_types::{ErrorDetails, SupportId};

    #[test]
    fn a_role_is_named_by_its_whole_arn() {
        for arn in [
            "arn:aws:iam::123456789012:role/lake-reader",
            "arn:aws-cn:iam::123456789012:role/teams/data/lake_reader+a=b,c.d@e",
            "arn:aws-us-gov:iam::123456789012:role/r",
        ] {
            assert!(is_role_arn(arn), "{arn}");
        }
        for text in [
            "",
            "lake-reader",
            "arn:aws:iam::123456789012:user/reader",
            "arn:aws:iam::123456789012:role/",
            "arn:aws:iam::123456789012:role//reader",
            "arn:aws:iam::123456789012:role/reader/",
            "arn:aws:iam::12345678901:role/reader",
            "arn:aws:iam:eu-west-1:123456789012:role/reader",
            "arn:aws:sts::123456789012:role/reader",
            "arn:other:iam::123456789012:role/reader",
            "arn:aws:iam::123456789012:role/reader\n",
            "arn:aws:iam::123456789012:role/rea der",
            " arn:aws:iam::123456789012:role/reader",
            "arn:aws:iam::123456789012:role/a:b",
        ] {
            assert!(!is_role_arn(text), "{text:?}");
        }
        let long = format!("arn:aws:iam::123456789012:role/{}", "a".repeat(577));
        assert!(!is_role_arn(&long));
    }

    #[test]
    fn an_address_is_on_s3_and_apart_from_the_lake() -> Result<(), LocationError> {
        let lake = Location::parse("s3://platform/lake")?;
        let of = |url: &str| {
            address(Some(&lake), url)
                .map(|l| l.as_str().to_owned())
                .map_err(|(_, class)| class)
        };
        assert_eq!(
            of("s3a://customer/raw/"),
            Ok("s3://customer/raw".to_owned())
        );
        assert_eq!(of("s3://customer"), Ok("s3://customer".to_owned()));
        assert_eq!(
            of("s3://platform/lake2"),
            Ok("s3://platform/lake2".to_owned())
        );
        for url in [
            "s3://platform",
            "s3://platform/lake",
            "s3a://platform/lake/org/x/",
        ] {
            assert_eq!(
                of(url),
                Err(Some("KRISHIV_MANAGED_LOCATION_NOT_ALLOWED")),
                "{url}"
            );
        }
        let long = format!("s3://customer/{}", "a".repeat(MAX_URL));
        for url in [
            "",
            "gs://customer/raw",
            "s3://customer/a/../b",
            "file:///etc",
            &long,
        ] {
            assert_eq!(of(url), Err(None), "{url}");
        }
        Ok(())
    }

    #[test]
    fn a_file_address_does_not_tell_where_the_lake_is() -> Result<(), LocationError> {
        let lake = Location::parse("file:///srv/lake")?;
        for url in ["file:///srv/lake", "file:///srv/other"] {
            let refused = address(Some(&lake), url).err();
            assert_eq!(
                refused,
                Some((problem("url", "It must start with `s3://`."), None)),
                "{url}"
            );
        }
        Ok(())
    }

    const ROLE: &str = "arn:aws:iam::123456789012:role/lake-reader";

    fn role(arn: &str) -> StorageIdentity {
        StorageIdentity {
            role_arn: arn.to_owned(),
        }
    }

    fn body(error: ApiError) -> (Option<String>, Vec<String>) {
        let support =
            SupportId::from_bytes([0x11; 16]).unwrap_or_else(|_| unreachable!("not zero"));
        let error = error.into_envelope(support).error;
        let fields = match error.details {
            Some(ErrorDetails::Fields(fields)) => fields.into_iter().map(|p| p.field).collect(),
            _ => Vec::new(),
        };
        (error.class, fields)
    }

    #[test]
    fn a_credential_names_every_field_that_cannot_be_used() {
        let checked = credential("Lake", "aws", role(ROLE))
            .unwrap_or_else(|_| unreachable!("a usable credential"));
        assert_eq!(checked.name.name, "Lake");
        assert_eq!(checked.identity.role_arn, ROLE);
        let Err(error) = credential("", "gcp", role("lake-reader")) else {
            unreachable!("nothing here can be used")
        };
        assert_eq!(body(error).1, ["name", "cloud", "identity.role_arn"]);
    }

    #[test]
    fn a_location_is_refused_with_its_fields_and_its_class() {
        let lake =
            Location::parse("s3://platform/lake").unwrap_or_else(|_| unreachable!("an s3 address"));
        let checked = location(Some(&lake), "Raw", "s3://other/raw")
            .unwrap_or_else(|_| unreachable!("apart from the lake"));
        assert_eq!(checked.name.name, "Raw");
        assert_eq!(checked.url.as_str(), "s3://other/raw");
        let Err(error) = location(Some(&lake), "Raw", "s3://platform") else {
            unreachable!("it holds the lake")
        };
        assert_eq!(
            body(error),
            (
                Some("KRISHIV_MANAGED_LOCATION_NOT_ALLOWED".to_owned()),
                vec!["url".to_owned()]
            )
        );
        let Err(error) = location(Some(&lake), "", "ftp://other") else {
            unreachable!("neither can be used")
        };
        assert_eq!(body(error).1, ["name", "url"]);
    }

    #[test]
    fn without_a_lake_an_address_is_still_on_s3() {
        assert!(address(None, "s3://platform/lake").is_ok());
        assert!(address(None, "file:///srv/lake").is_err());
    }
}
