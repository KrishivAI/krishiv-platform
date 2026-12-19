// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
//! The program `krishiv-sandbox-files`: what `krishiv-sandboxd` starts, as the user code's user, for every file.

use std::process::ExitCode;

fn main() -> ExitCode {
    // The program's name is skipped and never read.
    // nosemgrep: rust.lang.security.args-os.args-os
    ExitCode::from(krishiv_sandboxd::files_main(std::env::args_os().skip(1)))
}
