// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
//! The program `krishiv-sandbox-files`: what `krishiv-sandboxd` starts, as the user code's user, for every file.

use std::process::ExitCode;

fn main() -> ExitCode {
    ExitCode::from(krishiv_sandboxd::files_main(std::env::args_os().skip(1)))
}
