// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The log writer, built beside the tests that start it.

use std::process::ExitCode;

fn main() -> ExitCode {
    // The name of the program is skipped.
    // nosemgrep: rust.lang.security.args-os.args-os
    let args = std::env::args_os().skip(1);
    ExitCode::from(krishiv_platform_logring::cli::main(args))
}
