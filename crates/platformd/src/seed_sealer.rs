// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The seal of an authenticator app's seed ([`SeedSealer`]) over the install's secrets store: the purpose
//! `identity.totp`, bound to the person, the credential and the kind, under the organization's key.

use std::sync::Arc;

use krishiv_platform_identity::credential::totp::{
    SeedFuture, SeedOf, SeedSealer, SeedUnavailable,
};
use krishiv_platform_secrets::file_root::FileRoot;
use krishiv_platform_secrets::{Purpose, Sealed, SecretValue, Secrets};
use zeroize::Zeroizing;

use crate::root_key::RootKeys;

/// [`SeedSealer`] over the root keys, which are read at the first use.
#[derive(Debug)]
pub(crate) struct RootSeeds(pub(crate) Arc<RootKeys>);

impl RootSeeds {
    async fn secrets(&self) -> Result<Arc<Secrets<FileRoot>>, SeedUnavailable> {
        self.0
            .secrets()
            .await
            .map_err(|e| SeedUnavailable(e.to_string()))?
            .ok_or_else(|| SeedUnavailable("the install has no root key".to_owned()))
    }
}

impl SeedSealer for RootSeeds {
    fn seal<'a>(&'a self, of: SeedOf, seed: &'a [u8]) -> SeedFuture<'a, Vec<u8>> {
        Box::pin(async move {
            let secrets = self.secrets().await?;
            let value = SecretValue::from_zeroizing(Zeroizing::new(seed.to_vec()));
            let sealed = secrets
                .seal(
                    of.org_id,
                    Purpose::IdentityTotp,
                    &[
                        of.principal_id.as_bytes(),
                        of.credential_id.as_bytes(),
                        b"totp",
                    ],
                    &value,
                )
                .await
                .map_err(unavailable)?;
            Ok(sealed.as_bytes().to_vec())
        })
    }

    fn open<'a>(&'a self, of: SeedOf, sealed: &'a [u8]) -> SeedFuture<'a, Zeroizing<Vec<u8>>> {
        Box::pin(async move {
            let secrets = self.secrets().await?;
            let sealed = Sealed::parse(sealed.to_vec()).map_err(unavailable)?;
            let value = secrets
                .open(
                    of.org_id,
                    Purpose::IdentityTotp,
                    &[
                        of.principal_id.as_bytes(),
                        of.credential_id.as_bytes(),
                        b"totp",
                    ],
                    &sealed,
                )
                .await
                .map_err(unavailable)?;
            Ok(Zeroizing::new(value.expose().to_vec()))
        })
    }
}

fn unavailable(error: krishiv_platform_secrets::SecretError) -> SeedUnavailable {
    SeedUnavailable(error.to_string())
}
