// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! `krishiv-logwriter`: the log writer of a `local` member (`sandboxes.md` "The log writer"). The launch step
//! starts it with the member's output pipe as standard input; see `krishiv_platform_logring::cli`.

fn main() -> std::process::ExitCode {
    std::process::ExitCode::from(krishiv_platform_logring::cli::main(
        // The arguments after the program name are data the parser checks; the program name (the first,
        // caller-chosen element) is skipped and decides nothing.
        // nosemgrep: rust.lang.security.args-os.args-os
        std::env::args_os().skip(1),
    ))
}
