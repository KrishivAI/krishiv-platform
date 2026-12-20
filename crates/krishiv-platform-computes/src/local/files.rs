// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `local` backend's small file steps, from [`krishiv_platform_backend_common::files`].

use std::path::Path;

use krishiv_platform_backend_common::files as common;
use serde_json::{Map, Value};

use super::errors::shared;
use crate::backend::BackendError;

pub(super) use common::{make_dir, ts_field, u16_field, uuid_field, write_replace};

pub(super) fn read_object(path: &Path) -> Result<Option<Map<String, Value>>, BackendError> {
    common::read_object(path).map_err(shared)
}
