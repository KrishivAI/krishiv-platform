// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The session policy of lock 1: the JSON document a `sts` backend sends with `AssumeRole`, so the key it gets
//! reaches only the prefix and only the mode's actions.
//!
//! Phase 1 writes the templates of the client modes and of `commit`, `maintain` and `stage`; the copy, Git, keeper and
//! cloud modes are later items (ST-T15g, ST-T9, ST-T6) and are refused here. No template ever holds
//! `s3:DeleteObjectVersion` or `s3:PutLifecycleConfiguration`.
//!
//! **Create-only puts** are written as AWS's "enforce conditional writes" page shows them (read 2026-12-01): the
//! object-creating calls need the header (`"Null": {"s3:if-none-match": "false"}`), and the calls that create no
//! object (`CreateMultipartUpload`, `UploadPart`, `UploadPartCopy`) pass by `"Bool":
//! {"s3:ObjectCreationOperation": "false"}` (a Bool key, not operation names). **The `Aws` dialect has not met a
//! real AWS STS yet**: only MinIO runs in the tests (the AWS run is a queue row).
//!
//! **The volume's `.staging/` and `.versions/`** are denied to whole-volume client keys with `s3:*` on their
//! objects and `s3:ListBucket` with those `s3:prefix` values. A listing of the volume's own prefix, or of any
//! shorter prefix of the two folders (`<volume>/.staging` without its `/`, `<volume>/.`), still returns their
//! entries, because S3 cannot filter a listing: "can neither list" holds for a listing of the two folders, not for
//! one of the whole volume. A `read` key for one exact file is alike: S3 reads the one `s3:prefix` it may list as a
//! string, so it also returns the entries of files whose keys begin with that file's. An entry holds the key, size,
//! time and `ETag`; the objects themselves stay unreadable.

use serde_json::{Value, json};

use super::{AccessMode, KeyMode, Place, Prefix, Reserved, StorageError};

/// Which STS reads the policy (`krishiv.platform.storage.sts.dialect`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PolicyDialect {
    /// AWS STS: the templates.1 writes them.
    #[default]
    Aws,
    /// MinIO's STS, which refuses a policy holding `s3:if-none-match` or `s3:ObjectCreationOperation` (MinIO
    /// RELEASE.2026-11-09): create-only puts become plain `PutObject`, so a `write` or `commit` key can overwrite.
    /// It has no `${*}`, `${?}` and `${$}` either: `a${*}/` is `a${`, any text, `}/`, another person's folder. So a path
    /// with `*`, `?` or `${` gets no key, and any other is written as it is.
    Minio,
}

impl PolicyDialect {
    /// `prefix` as a resource ARN or an `s3:prefix` value of this dialect names it, and nothing else.
    fn literal(self, prefix: &Prefix) -> Result<String, StorageError> {
        match self {
            Self::Aws => Ok(prefix.iam_escaped()),
            Self::Minio => {
                let path = prefix.as_str();
                if path.contains(['*', '?']) || path.contains("${") {
                    return Err(StorageError::PatternInPath {
                        prefix: path.to_owned(),
                    });
                }
                Ok(path.to_owned())
            }
        }
    }
}

/// The session policy for `mode` on `prefix` in `bucket`, for AWS STS, on a store whose root is the bucket's
/// top (`prefix` is then the full key prefix inside the bucket).
///
/// # Errors
/// [`StorageError::ModeNotAvailable`] for a mode with no phase-1 template; [`StorageError::WrongShape`] for
/// `commit` on an exact key (it needs the table's folder).
pub fn session_policy(
    bucket: &str,
    mode: AccessMode,
    prefix: &Prefix,
) -> Result<Value, StorageError> {
    session_policy_for(bucket, "", mode, prefix, PolicyDialect::Aws)
}

/// [`session_policy`] for `dialect`, on a store rooted at the folder `root` of the bucket (empty, or ending in
/// `/`). `prefix` is relative to `root`: the volume layout is read on it, before the root goes in front.
///
/// # Errors
/// As [`session_policy`]; [`StorageError::PrefixTooLong`] when the root and the prefix together pass the limit;
/// [`StorageError::PatternInPath`] for a path the dialect cannot name.
pub fn session_policy_for(
    bucket: &str,
    root: &str,
    mode: AccessMode,
    prefix: &Prefix,
    dialect: PolicyDialect,
) -> Result<Value, StorageError> {
    let place = prefix.place();
    let sep = if root.is_empty() || root.ends_with('/') {
        ""
    } else {
        "/"
    };
    let full = format!("{root}{sep}{}", prefix.as_str());
    let prefix = &if prefix.is_folder() {
        Prefix::folder(&full)?
    } else {
        Prefix::key(&full)?
    };
    let objects = object_arn(bucket, prefix, dialect)?;
    let mut statements = match mode {
        AccessMode::Read => read(bucket, prefix, dialect, &[])?,
        AccessMode::Write => {
            // An upload's resume lists its parts: on the one staging key alone, so no table's or volume's key has it.
            let one_staging_key =
                !prefix.is_folder() && place == Place::VolumeReserved(Reserved::Staging);
            let extra: &[&str] = if one_staging_key {
                &["s3:AbortMultipartUpload", "s3:ListMultipartUploadParts"]
            } else {
                &["s3:AbortMultipartUpload"]
            };
            let mut s = read(bucket, prefix, dialect, extra)?;
            s.extend(create_only(&objects, dialect));
            s
        }
        AccessMode::WriteFiles => read(
            bucket,
            prefix,
            dialect,
            &["s3:PutObject", "s3:AbortMultipartUpload", "s3:DeleteObject"],
        )?,
        AccessMode::DeleteFiles | AccessMode::Maintain => {
            read(bucket, prefix, dialect, &["s3:DeleteObject"])?
        }
        AccessMode::Commit => {
            if !prefix.is_folder() {
                return Err(StorageError::WrongShape {
                    prefix: prefix.to_string(),
                    expected: "a folder",
                });
            }
            let metadata = Prefix::folder(&format!("{}metadata", prefix.as_str()))?;
            let objects = object_arn(bucket, &metadata, dialect)?;
            let mut s = vec![allow(&["s3:AbortMultipartUpload"], &objects)];
            s.extend(create_only(&objects, dialect));
            s
        }
        AccessMode::Stage => {
            if place != Place::LoadAttempt {
                return Err(StorageError::WrongShape {
                    prefix: prefix.to_string(),
                    expected: "one load attempt's staging folder",
                });
            }
            let mut s = vec![allow(&["s3:AbortMultipartUpload"], &objects)];
            s.extend(create_only(&objects, dialect));
            s
        }
        AccessMode::ShareWrite | AccessMode::ShareRead => {
            if place != Place::ShareFolder {
                return Err(StorageError::WrongShape {
                    prefix: prefix.to_string(),
                    expected: "one result share's folder",
                });
            }
            if mode == AccessMode::ShareRead {
                vec![allow(&["s3:GetObject"], &objects)]
            } else {
                let mut s = vec![allow(&["s3:AbortMultipartUpload"], &objects)];
                s.extend(create_only(&objects, dialect));
                s
            }
        }
        AccessMode::FileCopy
        | AccessMode::VersionCopy
        | AccessMode::GitSides
        | AccessMode::Keeper
        | AccessMode::PurgeOrg
        | AccessMode::NetRestore
        | AccessMode::PurgedCheck => {
            return Err(StorageError::ModeNotAvailable {
                mode,
                key_mode: KeyMode::Sts,
            });
        }
    };
    // The volume's own staging and version folders stay out of every client key; `maintain` is cut for exactly
    // those folders, so it keeps them. The denies name the volume root: a key on a folder inside the volume
    // does not reach the root's folders, and its own `.staging/` is a user's folder. Client keys above volume
    // roots or inside the two folders are refused before this (`check_caller`).
    if place == Place::VolumeRoot && mode.is_client() {
        let p = dialect.literal(prefix)?;
        statements.push(json!({
            "Effect": "Deny",
            "Action": "s3:*",
            "Resource": [
                format!("arn:aws:s3:::{bucket}/{p}.staging/*"),
                format!("arn:aws:s3:::{bucket}/{p}.versions/*"),
            ],
        }));
        statements.push(json!({
            "Effect": "Deny",
            "Action": "s3:ListBucket",
            "Resource": format!("arn:aws:s3:::{bucket}"),
            "Condition": { "StringLike": { "s3:prefix": [
                format!("{p}.staging/*"),
                format!("{p}.versions/*"),
            ] } },
        }));
    }
    Ok(json!({ "Version": "2012-10-17", "Statement": statements }))
}

fn object_arn(
    bucket: &str,
    prefix: &Prefix,
    dialect: PolicyDialect,
) -> Result<String, StorageError> {
    let star = if prefix.is_folder() { "*" } else { "" };
    let path = dialect.literal(prefix)?;
    Ok(format!("arn:aws:s3:::{bucket}/{path}{star}"))
}

fn allow(actions: &[&str], resource: &str) -> Value {
    json!({ "Effect": "Allow", "Action": actions, "Resource": resource })
}

/// `GetObject` and `extra` on the prefix's objects in one statement, and `ListBucket` under it: names the
/// prefix once per statement, as few times as the mode allows.
fn read(
    bucket: &str,
    prefix: &Prefix,
    dialect: PolicyDialect,
    extra: &[&str],
) -> Result<Vec<Value>, StorageError> {
    let path = dialect.literal(prefix)?;
    let condition = if prefix.is_folder() {
        json!({ "StringLike": { "s3:prefix": [format!("{path}*")] } })
    } else {
        json!({ "StringEquals": { "s3:prefix": [path] } })
    };
    let mut actions = vec!["s3:GetObject"];
    actions.extend_from_slice(extra);
    Ok(vec![
        allow(&actions, &object_arn(bucket, prefix, dialect)?),
        json!({
            "Effect": "Allow",
            "Action": ["s3:ListBucket"],
            "Resource": format!("arn:aws:s3:::{bucket}"),
            "Condition": condition,
        }),
    ])
}

/// Create-only puts: every upload call is the one action `s3:PutObject`, so the object-creating requests
/// (`PutObject`, `CompleteMultipartUpload`) need `If-None-Match`, and the calls that create no object (an upload's
/// start, a part) pass by `s3:ObjectCreationOperation` false; AWS's own form (see the module doc). MinIO takes
/// neither condition key: there the put is plain.
fn create_only(objects: &str, dialect: PolicyDialect) -> Vec<Value> {
    if dialect == PolicyDialect::Minio {
        return vec![allow(&["s3:PutObject"], objects)];
    }
    vec![
        json!({
            "Effect": "Allow",
            "Action": ["s3:PutObject"],
            "Resource": objects,
            "Condition": { "Null": { "s3:if-none-match": "false" } },
        }),
        json!({
            "Effect": "Allow",
            "Action": ["s3:PutObject"],
            "Resource": objects,
            "Condition": { "Bool": { "s3:ObjectCreationOperation": "false" } },
        }),
    ]
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::unwrap_used,
        reason = "a test fixture that does not parse fails the test at once"
    )]

    use serde_json::Value;

    use super::session_policy;
    use crate::storage::{AccessMode, Prefix, StorageError};

    fn actions(policy: &Value, effect: &str) -> Vec<String> {
        let mut out = Vec::new();
        for s in policy["Statement"].as_array().into_iter().flatten() {
            if s["Effect"] == effect {
                for a in s["Action"].as_array().into_iter().flatten() {
                    out.push(a.as_str().unwrap_or_default().to_owned());
                }
            }
        }
        out
    }

    fn table() -> Prefix {
        Prefix::folder("o/a/w/b/t/x").unwrap()
    }

    #[test]
    fn read_cannot_write_or_delete() {
        let p = session_policy("lake", AccessMode::Read, &table()).unwrap();
        let allowed = actions(&p, "Allow");
        assert_eq!(allowed, ["s3:GetObject", "s3:ListBucket"]);
        let w = session_policy("lake", AccessMode::Write, &table()).unwrap();
        assert_eq!(
            actions(&w, "Allow"),
            [
                "s3:GetObject",
                "s3:AbortMultipartUpload",
                "s3:ListBucket",
                "s3:PutObject",
                "s3:PutObject"
            ]
        );
    }

    #[test]
    fn only_a_key_on_one_staging_key_lists_parts() {
        let lists = |mode, prefix: &Prefix| {
            let p = session_policy("lake", mode, prefix).unwrap();
            actions(&p, "Allow")
                .iter()
                .any(|a| a == "s3:ListMultipartUploadParts")
        };
        let staged = Prefix::key("o/a/w/b/v/c/.staging/h").unwrap();
        assert!(lists(AccessMode::Write, &staged));
        assert!(!lists(AccessMode::Read, &staged));
        let others = [
            table(),
            Prefix::folder("o/a/w/b/v/c").unwrap(),
            Prefix::key("o/a/w/b/v/c/f/file").unwrap(),
        ];
        for other in others {
            assert!(!lists(AccessMode::Write, &other), "{other}");
        }
    }

    #[test]
    fn a_table_write_key_cannot_delete_and_puts_create_only() {
        let p = session_policy("lake", AccessMode::Write, &table()).unwrap();
        assert!(!actions(&p, "Allow").iter().any(|a| a == "s3:DeleteObject"));
        let puts: Vec<&Value> = p["Statement"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|s| s["Action"][0] == "s3:PutObject")
            .collect();
        assert_eq!(puts.len(), 2, "{p}");
        assert_eq!(
            puts[0]["Condition"],
            serde_json::json!({ "Null": { "s3:if-none-match": "false" } })
        );
        assert_eq!(
            puts[1]["Condition"],
            serde_json::json!({ "Bool": { "s3:ObjectCreationOperation": "false" } })
        );
        for s in &puts {
            assert_eq!(s["Effect"], "Allow");
            assert_eq!(s["Resource"], "arn:aws:s3:::lake/o/a/w/b/t/x/*");
        }
    }

    #[test]
    fn whole_volume_keys_cannot_reach_or_list_staging_and_versions() {
        // three volume shapes.
        for root in [
            "o/a/w/b/v/vol",
            "o/a/w/b/c/cat/v/vol",
            "o/a/w/b/users/p/v/vol",
        ] {
            let volume = Prefix::folder(root).unwrap();
            for mode in [
                AccessMode::Read,
                AccessMode::Write,
                AccessMode::WriteFiles,
                AccessMode::DeleteFiles,
            ] {
                let p = session_policy("lake", mode, &volume).unwrap();
                let denies: Vec<&Value> = p["Statement"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|s| s["Effect"] == "Deny")
                    .collect();
                assert_eq!(denies.len(), 2, "{mode:?}: {p}");
                assert_eq!(denies[0]["Action"], "s3:*");
                assert_eq!(
                    denies[0]["Resource"],
                    serde_json::json!([
                        format!("arn:aws:s3:::lake/{root}/.staging/*"),
                        format!("arn:aws:s3:::lake/{root}/.versions/*")
                    ])
                );
                assert_eq!(denies[1]["Action"], "s3:ListBucket");
                assert_eq!(
                    denies[1]["Condition"]["StringLike"]["s3:prefix"],
                    serde_json::json!([
                        format!("{root}/.staging/*"),
                        format!("{root}/.versions/*")
                    ])
                );
            }
            // A folder inside the volume gets none: the root's folders are not under it.
            let inner = Prefix::folder(&format!("{root}/reports")).unwrap();
            let r = session_policy("lake", AccessMode::Read, &inner).unwrap();
            assert!(!r.to_string().contains("Deny"), "{r}");
            // `maintain` is cut for those folders, and an exact key has none.
            let m = session_policy("lake", AccessMode::Maintain, &volume).unwrap();
            assert!(!m.to_string().contains("Deny"));
            let key = Prefix::key(&format!("{root}/f")).unwrap();
            let k = session_policy("lake", AccessMode::Read, &key).unwrap();
            assert!(!k.to_string().contains("Deny"));
            // A user's folder named like the layout inside a volume is not a volume root (finding 1 (c)).
            for nested in ["data/v/2024", "data/c/x/v/y"] {
                let user = Prefix::folder(&format!("{root}/{nested}")).unwrap();
                let u = session_policy("lake", AccessMode::Read, &user).unwrap();
                assert!(!u.to_string().contains("Deny"), "{u}");
            }
        }
        // A table carries none.
        for table in ["o/a/w/b/c/cat/t/tbl", "o/a/w/b/users/p/t/tbl"] {
            let t =
                session_policy("lake", AccessMode::Write, &Prefix::folder(table).unwrap()).unwrap();
            assert!(!t.to_string().contains("Deny"), "{t}");
        }
    }

    #[test]
    fn the_layout_is_read_before_the_root_goes_in_front() {
        use super::{PolicyDialect, session_policy_for};
        let volume = Prefix::folder("o/a/w/b/v/vol").unwrap();
        let p = session_policy_for(
            "lake",
            "lakes/eu/",
            AccessMode::Read,
            &volume,
            PolicyDialect::Aws,
        )
        .unwrap();
        assert_eq!(
            p["Statement"][2]["Resource"],
            serde_json::json!([
                "arn:aws:s3:::lake/lakes/eu/o/a/w/b/v/vol/.staging/*",
                "arn:aws:s3:::lake/lakes/eu/o/a/w/b/v/vol/.versions/*"
            ])
        );
        // A root that itself looks like a volume does not make a table one.
        let table = Prefix::folder("o/a/w/b/t/x").unwrap();
        let t = session_policy_for(
            "lake",
            "o/r/w/s/v/",
            AccessMode::Read,
            &table,
            PolicyDialect::Aws,
        )
        .unwrap();
        assert!(!t.to_string().contains("Deny"), "{t}");
    }

    #[test]
    fn no_mode_holds_delete_object_version_or_lifecycle() {
        for mode in AccessMode::ALL {
            if let Ok(p) = session_policy("lake", mode, &table()) {
                let text = p.to_string();
                assert!(!text.contains("DeleteObjectVersion"), "{mode:?}");
                assert!(!text.contains("PutLifecycleConfiguration"), "{mode:?}");
            }
        }
    }

    #[test]
    fn the_resource_is_the_escaped_prefix_and_list_is_conditioned() {
        let p = session_policy(
            "lake",
            AccessMode::Read,
            &Prefix::folder("o/a/w/b/v/r*").unwrap(),
        )
        .unwrap();
        assert_eq!(
            p["Statement"][0]["Resource"],
            "arn:aws:s3:::lake/o/a/w/b/v/r${*}/*"
        );
        assert_eq!(
            p["Statement"][1]["Condition"]["StringLike"]["s3:prefix"][0],
            "o/a/w/b/v/r${*}/*"
        );
        assert_eq!(p["Statement"][2]["Effect"], "Deny");
    }

    #[test]
    fn commit_reaches_only_the_metadata_folder() {
        let p = session_policy("lake", AccessMode::Commit, &table()).unwrap();
        for s in p["Statement"].as_array().unwrap() {
            assert!(
                s["Resource"]
                    .as_str()
                    .unwrap()
                    .starts_with("arn:aws:s3:::lake/o/a/w/b/t/x/metadata/")
            );
        }
        let key = Prefix::key("o/a/w/b/t/x/f").unwrap();
        assert!(matches!(
            session_policy("lake", AccessMode::Commit, &key),
            Err(StorageError::WrongShape { .. })
        ));
    }

    #[test]
    fn a_stage_key_only_puts_under_its_one_attempt() {
        use super::{PolicyDialect, session_policy_for};
        let attempt = Prefix::folder("o/a/w/b/_staging/loads/op/1").unwrap();
        for dialect in [PolicyDialect::Aws, PolicyDialect::Minio] {
            let p =
                session_policy_for("lake", "eu/", AccessMode::Stage, &attempt, dialect).unwrap();
            for action in actions(&p, "Allow") {
                assert!(
                    ["s3:PutObject", "s3:AbortMultipartUpload"].contains(&action.as_str()),
                    "{action}"
                );
            }
            for s in p["Statement"].as_array().unwrap() {
                assert_eq!(
                    s["Resource"],
                    "arn:aws:s3:::lake/eu/o/a/w/b/_staging/loads/op/1/*"
                );
            }
        }
        let aws = session_policy("lake", AccessMode::Stage, &attempt).unwrap();
        assert!(aws.to_string().contains("s3:if-none-match"));
        // An attempt named like a pattern is one folder, not a pattern.
        let odd = Prefix::folder("o/a/w/b/_staging/loads/o*p/1?$").unwrap();
        let p = session_policy("lake", AccessMode::Stage, &odd).unwrap();
        for s in p["Statement"].as_array().unwrap() {
            assert_eq!(
                s["Resource"],
                "arn:aws:s3:::lake/o/a/w/b/_staging/loads/o${*}p/1${?}${$}/*"
            );
        }
        assert!(matches!(
            session_policy_for("lake", "", AccessMode::Stage, &odd, PolicyDialect::Minio),
            Err(StorageError::PatternInPath { .. })
        ));
        for elsewhere in [
            table(),
            Prefix::folder("o/a/w/b/_staging/loads/op").unwrap(),
            Prefix::key("o/a/w/b/_staging/loads/op/1/f").unwrap(),
            Prefix::folder("o/a/w/b/v/vol").unwrap(),
        ] {
            assert!(matches!(
                session_policy("lake", AccessMode::Stage, &elsewhere),
                Err(StorageError::WrongShape { .. })
            ));
        }
    }

    #[test]
    fn a_share_key_reaches_its_one_share() {
        use super::{PolicyDialect, session_policy_for};
        let share = Prefix::folder("o/a/w/b/v/vol/shares/s1").unwrap();
        for dialect in [PolicyDialect::Aws, PolicyDialect::Minio] {
            for (mode, may) in [
                (
                    AccessMode::ShareWrite,
                    &["s3:PutObject", "s3:AbortMultipartUpload"][..],
                ),
                (AccessMode::ShareRead, &["s3:GetObject"][..]),
            ] {
                let p = session_policy_for("lake", "eu/", mode, &share, dialect).unwrap();
                for action in actions(&p, "Allow") {
                    assert!(may.contains(&action.as_str()), "{mode:?} {action}");
                }
                for s in p["Statement"].as_array().unwrap() {
                    assert_eq!(
                        s["Resource"],
                        "arn:aws:s3:::lake/eu/o/a/w/b/v/vol/shares/s1/*"
                    );
                }
            }
        }
        for elsewhere in [
            table(),
            Prefix::folder("o/a/w/b/v/vol").unwrap(),
            Prefix::folder("o/a/w/b/v/vol/shares").unwrap(),
            Prefix::key("o/a/w/b/v/vol/shares/s1/page-0.json").unwrap(),
        ] {
            for mode in [AccessMode::ShareWrite, AccessMode::ShareRead] {
                assert!(matches!(
                    session_policy("lake", mode, &elsewhere),
                    Err(StorageError::WrongShape { .. })
                ));
            }
        }
    }

    #[test]
    fn the_minio_dialect_has_no_condition_keys_minio_refuses() {
        use super::{PolicyDialect, session_policy_for};
        for mode in [AccessMode::Write, AccessMode::Commit] {
            let aws = session_policy_for("lake", "", mode, &table(), PolicyDialect::Aws).unwrap();
            assert_eq!(aws, session_policy("lake", mode, &table()).unwrap());
            assert!(aws.to_string().contains("s3:if-none-match"));
            let minio =
                session_policy_for("lake", "", mode, &table(), PolicyDialect::Minio).unwrap();
            let text = minio.to_string();
            assert!(!text.contains("s3:if-none-match"), "{text}");
            assert!(!text.contains("s3:ObjectCreationOperation"), "{text}");
            assert!(actions(&minio, "Allow").contains(&"s3:PutObject".to_owned()));
            assert!(!actions(&minio, "Allow").contains(&"s3:DeleteObject".to_owned()));
        }
        assert_eq!(PolicyDialect::default(), PolicyDialect::Aws);
    }

    #[test]
    fn a_path_minio_reads_as_a_pattern_gets_no_key_there() {
        use super::{PolicyDialect, session_policy_for};
        let minio = |mode, prefix: &Prefix| {
            session_policy_for("lake", "", mode, prefix, PolicyDialect::Minio)
        };
        for name in ["a*", "a?", "a${x}", "${aws:username}"] {
            let path = format!("o/a/w/b/v/vol/{name}");
            for prefix in [Prefix::folder(&path).unwrap(), Prefix::key(&path).unwrap()] {
                for mode in [
                    AccessMode::Read,
                    AccessMode::Write,
                    AccessMode::WriteFiles,
                    AccessMode::DeleteFiles,
                ] {
                    let got = minio(mode, &prefix);
                    assert!(
                        matches!(got, Err(StorageError::PatternInPath { .. })),
                        "{mode:?} {prefix}: {got:?}"
                    );
                    session_policy("lake", mode, &prefix).unwrap();
                }
            }
        }
        // The root counts too: it is part of the path the policy names.
        assert!(matches!(
            session_policy_for(
                "lake",
                "l*/",
                AccessMode::Read,
                &table(),
                PolicyDialect::Minio
            ),
            Err(StorageError::PatternInPath { .. })
        ));
        let plain = Prefix::folder("o/a/w/b/v/vol/a$x$").unwrap();
        let policy = minio(AccessMode::Read, &plain).unwrap();
        assert_eq!(
            policy["Statement"][0]["Resource"],
            "arn:aws:s3:::lake/o/a/w/b/v/vol/a$x$/*"
        );
    }

    #[test]
    fn later_modes_are_refused() {
        let r = session_policy("lake", AccessMode::PurgedCheck, &table());
        assert!(matches!(r, Err(StorageError::ModeNotAvailable { .. })));
    }
}
