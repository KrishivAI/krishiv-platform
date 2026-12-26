// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The console's files compiled into the binary.

/// The console's built files compiled in by the `console` feature (`build.rs`); empty without the feature or
/// without a build, and then the public listener answers console paths with a one-line page.
pub static CONSOLE_FILES: &[(&str, &[u8])] =
    include!(concat!(env!("OUT_DIR"), "/console_files.rs"));
