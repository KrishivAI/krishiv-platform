// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The seal of an organization's mail password ([`PasswordSealer`]) over the install's secrets store: the purpose
//! `mail.password`, bound to the host, the port and the user name, under the organization's key.

use std::sync::Arc;

use krishiv_platform_identity::org_mail::{
    PasswordOf, PasswordSealer, SealFuture, SealUnavailable,
};
use krishiv_platform_secrets::file_root::FileRoot;
use krishiv_platform_secrets::{Purpose, Sealed, SecretError, SecretValue, Secrets};
use krishiv_platform_types::Secret;
use krishiv_platform_types::log::Cause;
use zeroize::Zeroizing;

use crate::root_key::RootKeys;

/// [`PasswordSealer`] over the root keys, which are read at the first use.
#[derive(Debug)]
pub(crate) struct RootMailPasswords(pub(crate) Arc<RootKeys>);

impl RootMailPasswords {
    async fn secrets(&self) -> Result<Arc<Secrets<FileRoot>>, SealUnavailable> {
        self.0
            .secrets()
            .await
            .map_err(|_| SealUnavailable(Cause::new("the root key could not be read")))?
            .ok_or_else(|| SealUnavailable(Cause::new("the install has no root key")))
    }
}

impl PasswordSealer for RootMailPasswords {
    fn seal<'a>(&'a self, of: PasswordOf<'a>, password: &'a Secret) -> SealFuture<'a, Vec<u8>> {
        Box::pin(async move {
            let secrets = self.secrets().await?;
            let value =
                SecretValue::from_zeroizing(Zeroizing::new(password.expose().as_bytes().to_vec()));
            let sealed = secrets
                .seal(
                    of.org_id,
                    Purpose::MailPassword,
                    &[
                        of.host.as_bytes(),
                        of.port.to_string().as_bytes(),
                        of.username.as_bytes(),
                    ],
                    &value,
                )
                .await
                .map_err(|e| unavailable(&e))?;
            Ok(sealed.as_bytes().to_vec())
        })
    }

    fn open<'a>(
        &'a self,
        of: PasswordOf<'a>,
        sealed: &'a [u8],
    ) -> SealFuture<'a, Zeroizing<Vec<u8>>> {
        Box::pin(async move {
            let secrets = self.secrets().await?;
            let sealed = Sealed::parse(sealed.to_vec()).map_err(|e| unavailable(&e))?;
            let value = secrets
                .open(
                    of.org_id,
                    Purpose::MailPassword,
                    &[
                        of.host.as_bytes(),
                        of.port.to_string().as_bytes(),
                        of.username.as_bytes(),
                    ],
                    &sealed,
                )
                .await
                .map_err(|e| unavailable(&e))?;
            Ok(Zeroizing::new(value.expose().to_vec()))
        })
    }
}

/// The error for the log: which kind it is, and no value.
fn unavailable(error: &SecretError) -> SealUnavailable {
    SealUnavailable(match error {
        SecretError::Unreadable { .. } | SecretError::SealedUnreadable => {
            Cause::new("the sealed password does not open")
        }
        SecretError::KeyRefused(_) => Cause::new("the root key refused"),
        SecretError::KeyUnavailable(_) => Cause::new("the root key is unavailable"),
        SecretError::Store(error) => {
            Cause::new("the secrets store: ").cause(&krishiv_platform_api::store_cause(error))
        }
        _ => Cause::new("the secrets store failed"),
    })
}

#[cfg(test)]
mod tests {
    use krishiv_platform_secrets::file_root::create_root_key_file;
    use krishiv_platform_store::install::init_identity;
    use krishiv_platform_testkit::TestDb;
    use uuid::Uuid;

    use super::*;
    use crate::root_key::RootKeyFiles;
    use krishiv_platform_telemetry::metrics::Metrics;

    #[tokio::test]
    async fn a_sealed_password_opens_only_for_its_organization_server_and_user()
    -> Result<(), Box<dyn std::error::Error>> {
        let db = TestDb::new().await?;
        let dir = tempfile::tempdir()?;
        let current = dir.path().join("root.key");
        create_root_key_file(&current)?;
        let other = Uuid::new_v4();
        let mut tx = db.store.cross_organization().await?;
        let org_id = init_identity(&mut tx, Uuid::new_v4(), Some("eu-1"), None)
            .await?
            .org_id;
        tx.commit().await?;
        for id in [org_id, other] {
            let mut tx = db.store.organization(id).await?;
            sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, $2, $2)")
                .bind(id)
                .bind(id.to_string())
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
        }
        let files = RootKeyFiles {
            current,
            old: Vec::new(),
        };
        let keys = Arc::new(RootKeys::new(
            db.store.clone(),
            files,
            Arc::new(Metrics::new()),
        ));
        let sealer = RootMailPasswords(Arc::clone(&keys));
        let of = PasswordOf {
            org_id,
            host: "mail.example",
            port: 587,
            username: "robot",
        };
        let sealed = sealer.seal(of, &Secret::new("canary-password")).await?;
        assert!(!sealed.windows(6).any(|w| w == b"canary"));
        assert_eq!(
            sealer.open(of, &sealed).await?.as_slice(),
            b"canary-password"
        );
        // The other organization has a key of its own too.
        let elsewhere = PasswordOf {
            org_id: other,
            ..of
        };
        sealer.seal(elsewhere, &Secret::new("x")).await?;
        for wrong in [
            elsewhere,
            PasswordOf {
                host: "mail.example.org",
                ..of
            },
            PasswordOf { port: 465, ..of },
            PasswordOf {
                username: "robot2",
                ..of
            },
        ] {
            assert!(sealer.open(wrong, &sealed).await.is_err(), "{wrong:?}");
        }
        let secrets = keys.secrets().await?.ok_or("there is a root key")?;
        let fields: [&[u8]; 3] = [b"mail.example", b"587", b"robot"];
        let parsed = Sealed::parse(sealed)?;
        assert!(
            secrets
                .open(org_id, Purpose::WebhookSigning, &fields, &parsed)
                .await
                .is_err()
        );
        Ok(())
    }
}
