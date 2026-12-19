// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
//! The certificate authorities user code trusts: those of its image, or a built-in set when the image has none. The
//! platform's own roots, which the sandbox manager pushes as `trust.pem`, are added to them.

use std::fmt::Write as _;
use std::fs::OpenOptions;
use std::io::Read as _;
use std::os::unix::fs::OpenOptionsExt as _;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

/// Where images keep their store, in the order they are tried.
const STORES: &[&str] = &[
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/pki/tls/certs/ca-bundle.crt",
    "/etc/ssl/cert.pem",
];
/// The largest store read: with the pushed roots it has to fit one control frame. Debian's is 220 KiB.
const MAX_STORE: u64 = 512 * 1024;

const BEGIN: &str = "-----BEGIN CERTIFICATE-----";
const END: &str = "-----END CERTIFICATE-----";

/// The image's store as PEM, read once, before any user code can change it.
pub(crate) fn load() -> String {
    for path in STORES {
        match read(path) {
            Ok(Some(pem)) => {
                crate::note(format_args!("trusting the image's certificates of {path}"));
                return pem;
            }
            Ok(None) => {}
            Err(why) => crate::note(format_args!("{path} is not used: {why}")),
        }
    }
    crate::note(format_args!(
        "the image has no certificates; trusting the built-in set"
    ));
    built_in()
}

fn read(path: &str) -> Result<Option<String>, String> {
    // Not blocking: the image decides what is at this path, and opening a pipe would wait for ever.
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path);
    let file = match file {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    if !file.metadata().is_ok_and(|m| m.is_file()) {
        return Err("it is not a regular file".to_owned());
    }
    let mut bytes = Vec::new();
    file.take(MAX_STORE + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_STORE {
        return Err(format!("it is larger than {MAX_STORE} bytes"));
    }
    let pem = certificates(&String::from_utf8_lossy(&bytes));
    if pem.is_empty() {
        return Err("it holds no certificate".to_owned());
    }
    Ok(Some(pem))
}

/// Only the certificates of `text`. The agent may read files user code may not, and the image chose where the path
/// leads, so nothing else is passed on.
fn certificates(text: &str) -> String {
    let mut out = String::new();
    let mut block: Option<String> = None;
    for line in text.lines().map(str::trim) {
        if line == BEGIN {
            block = Some(String::new());
        } else if line == END {
            if let Some(body) = block.take().filter(|b| !b.is_empty()) {
                let _ = writeln!(out, "{BEGIN}\n{body}{END}");
            }
        } else if let Some(body) = &mut block {
            if line
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b))
            {
                let _ = writeln!(body, "{line}");
            } else {
                block = None;
            }
        }
    }
    out
}

fn built_in() -> String {
    let mut out = String::new();
    for der in webpki_root_certs::TLS_SERVER_ROOT_CERTS {
        let _ = writeln!(out, "{BEGIN}");
        let body = STANDARD.encode(der);
        let mut rest = body.as_str();
        while !rest.is_empty() {
            let (line, after) = rest.split_at(rest.len().min(64));
            let _ = writeln!(out, "{line}");
            rest = after;
        }
        let _ = writeln!(out, "{END}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{BEGIN, END, MAX_STORE, built_in, certificates};

    #[test]
    fn only_certificates_are_passed_on() {
        let text = format!(
            "# a comment\n{BEGIN}\r\nAAAA\r\n{END}\r\npassword\n{BEGIN}\nnot: base64\n{END}\n"
        );
        assert_eq!(certificates(&text), format!("{BEGIN}\nAAAA\n{END}\n"));
        assert_eq!(certificates("password"), "");
    }

    #[test]
    fn the_built_in_set_is_pem_and_fits() {
        let pem = built_in();
        assert!(pem.matches(BEGIN).count() > 50);
        assert_eq!(certificates(&pem), pem);
        assert!((pem.len() as u64) < MAX_STORE);
    }
}
