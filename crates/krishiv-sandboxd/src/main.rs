// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
//! The program `krishiv-sandboxd`.

use std::process::ExitCode;

fn main() -> ExitCode {
    ExitCode::from(krishiv_sandboxd::main(std::env::args_os().skip(1)))
}
