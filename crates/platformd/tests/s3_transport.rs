// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `platformd`'s object store client against a real MinIO: the store takes its signatures, for keys a URL would
//! change too, and its answers are read whole or refused at the limit.

use std::error::Error;

use krishiv_platform_ext::storage::{
    AccessMode, Caller, KeyRequest, Prefix, StaticBackend, StorageBackend as _, StorageError,
};
use krishiv_platform_ext_tests::minio::Minio;
use platformd::s3_transport::StoreTransport;

#[tokio::test]
async fn minio_takes_what_the_client_signs_and_sends() -> Result<(), Box<dyn Error>> {
    let minio = Minio::new().await.map_err(|e| e.to_string())?;
    let store = minio
        .store_over(StoreTransport::new()?)
        .map_err(|e| e.to_string())?;
    let backend = StaticBackend::new(store);
    // A write, a server-side copy and a delete.
    backend.probe_copy_checksum().await?;

    let folder = Prefix::folder("o/1/t/1/")?;
    let body = vec![7_u8; 300_000];
    for name in ["plain.json", "sp ace+plus%41.json", "ünï.json"] {
        let key = Prefix::key(&format!("o/1/t/1/metadata/{name}"))?;
        let request = KeyRequest {
            org_id: "o".to_owned(),
            workspace_id: "w".to_owned(),
            principal_id: "p".to_owned(),
            object_id: "t".to_owned(),
            prefix: folder.clone(),
            mode: AccessMode::Commit,
            caller: Caller::CommitPath,
            member_id: None,
            support_id: "s".to_owned(),
        };
        backend.put_new(&request, &key, body.clone()).await?;
        assert!(
            matches!(
                backend.put_new(&request, &key, body.clone()).await,
                Err(StorageError::AlreadyExists { .. })
            ),
            "{name}: written once"
        );
        assert_eq!(backend.read(&key, 300_000).await?, body, "{name}");
        assert!(
            matches!(
                backend.read(&key, 299_999).await,
                Err(StorageError::TooLargeToRead { .. })
            ),
            "{name}: past the limit"
        );
        let found = backend.stat(&key).await?.ok_or("the object is there")?;
        assert_eq!(found.size, 300_000, "{name}");
        assert_eq!(backend.list(&folder).await?.len(), 1, "{name}");
        backend.delete(&key).await?;
        assert!(backend.stat(&key).await?.is_none(), "{name}: deleted");
    }
    Ok(())
}
