// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The sandbox agent, built beside the tests that start it.

use std::process::ExitCode;

fn main() -> ExitCode {
    // nosemgrep: rust.lang.security.args-os.args-os
    ExitCode::from(krishiv_sandboxd::main(std::env::args_os().skip(1)))
}
