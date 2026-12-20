// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
//! Descriptors that whoever started the agent left open, by mistake in most cases: a supervisor or a CI runner that
//! does not mark its own as close-on-exec. `enter` starts no program while there is one ([`crate::enter`]), so the
//! agent gives them up before it opens anything itself.

use std::os::fd::RawFd;

/// Closes every descriptor but standard input, output and error. Only for the first step of the program: later it
/// would close what the program itself uses.
pub(crate) fn close() -> std::io::Result<()> {
    let mut left: Vec<RawFd> = Vec::new();
    for entry in std::fs::read_dir("/proc/self/fd")? {
        let name = entry?.file_name();
        left.extend(name.to_str().and_then(|n| n.parse::<RawFd>().ok()));
    }
    for fd in left.into_iter().filter(|fd| *fd > 2) {
        // The folder that was just read is in the list and closed already. `enter` looks again at what is left.
        let _ = nix::unistd::close(fd);
    }
    Ok(())
}
