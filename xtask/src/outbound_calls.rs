// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `cargo xtask outbound-calls`: every source file that can open a connection to another machine is in [`OPENERS`],
//! with the row of `docs/privacy.md` that tells an admin about it. It reads the files under `crates/*/src` as Rust
//! tokens and fails:
//!
//! - a file that names a way to open a connection or look up a host ([`NAMES`], [`CALLS`]), or takes the
//!   `krishiv-platform-outbound` client, and is not in the list;
//! - a file in the list that no longer does;
//! - a file whose row is not in the page;
//! - a `use` that renames one of the types, whose calls this check would not see.
//!
//! Test files, test crates and items marked `#[cfg(test)]` are not read. It reads names, not types, so it does not
//! see a connection that a dependency opens by itself. `platformd`'s `sends_nothing` test watches the running program
//! for those.
//!
//! It also does not see a second destination added to a file that is in the list already, nor what a program that the
//! platform starts connects to. A new client library needs its names here.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use proc_macro2::{Delimiter, TokenStream, TokenTree};

use crate::files::tracked;
use crate::logging::{is_punct, line_of, past_item};

/// Names that open a connection or look up a host wherever they are used.
const NAMES: &[&str] = &[
    "AsyncSmtpConnection",
    "AsyncSmtpTransport",
    "HttpConnector",
    "HttpsConnector",
    "PgPoolOptions",
    "SmtpTransport",
    "SystemResolver",
    "TcpDial",
    "TcpSocket",
    "UdpSocket",
    "hyper_rustls",
    "lookup_host",
    "quinn",
    "reqwest",
    "to_socket_addrs",
];

/// `Type::function` pairs that open a connection; a function also stands for the longer names that begin with it.
const CALLS: &[(&str, &str)] = &[
    ("Channel", "connect"),
    ("Client", "try_default"),
    ("Client", "try_from"),
    ("Config", "infer"),
    ("Docker", "connect_with"),
    ("Endpoint", "client"),
    ("Endpoint", "from_"),
    ("Endpoint", "new"),
    ("PgConnection", "connect"),
    ("PgListener", "connect"),
    ("PgPool", "connect"),
    ("Pool", "connect"),
    ("Socket", "connect"),
    ("TcpStream", "connect"),
    ("net", "connect"),
];

/// The crate whose client the platform's own requests to outside addresses go through.
const OUTBOUND: &str = "krishiv_platform_outbound";

/// Where a file's connections go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum To {
    /// Another machine, or one that the admin's settings can put on another machine: the row of the page.
    Row(&'static str),
    /// The same machine whatever the settings are, or no byte is sent: why.
    Local(&'static str),
    /// The outbound crate itself: its users have the rows.
    Outbound,
}

const PAGE: &str = "docs/privacy.md";

/// Every file that opens connections.
const OPENERS: &[(&str, To)] = &[
    (
        "crates/krishiv-platform-collector/src/post.rs",
        To::Row("The platform's own programs"),
    ),
    (
        "crates/krishiv-platform-compute-docker/src/client.rs",
        To::Local("the Docker socket"),
    ),
    (
        "crates/krishiv-platform-compute-kubernetes/src/cluster.rs",
        To::Row("Kubernetes API"),
    ),
    (
        "crates/krishiv-platform-compute-kubernetes/src/doctor.rs",
        To::Row("Kubernetes API"),
    ),
    (
        "crates/krishiv-platform-egress/src/program.rs",
        To::Row("Hosts a sandbox may reach"),
    ),
    (
        "crates/krishiv-platform-engine-client/src/client.rs",
        To::Row("Computes"),
    ),
    (
        "crates/krishiv-platform-external-postgres/src/egress.rs",
        To::Row("A customer's PostgreSQL server"),
    ),
    (
        "crates/krishiv-platform-identity/src/exchange_keys.rs",
        To::Row("Token issuer"),
    ),
    (
        "crates/krishiv-platform-identity/src/oidc_client.rs",
        To::Row("Identity provider"),
    ),
    (
        "crates/krishiv-platform-mail/src/send.rs",
        To::Row("An organization's mail server"),
    ),
    (
        "crates/krishiv-platform-outbound/src/client.rs",
        To::Outbound,
    ),
    ("crates/krishiv-platform-outbound/src/lib.rs", To::Outbound),
    (
        "crates/krishiv-platform-outbound/src/resolve.rs",
        To::Outbound,
    ),
    (
        "crates/krishiv-platform-sandbox-docker/src/client.rs",
        To::Local("the Docker socket"),
    ),
    (
        "crates/krishiv-platform-sandbox-docker/src/lib.rs",
        To::Local("the port of a sandbox on this machine's Docker"),
    ),
    (
        "crates/krishiv-platform-sandbox-local/src/lib.rs",
        To::Local("a Unix socket"),
    ),
    (
        "crates/krishiv-platform-sandboxes/src/agents.rs",
        To::Row("The platform's own programs"),
    ),
    (
        "crates/krishiv-platform-store/src/listen.rs",
        To::Row("Database"),
    ),
    (
        "crates/krishiv-platform-store/src/migrate.rs",
        To::Row("Database"),
    ),
    (
        "crates/krishiv-platform-store/src/store.rs",
        To::Row("Database"),
    ),
    ("crates/krishiv-router/src/conn.rs", To::Row("Computes")),
    (
        "crates/krishiv-router/src/tls.rs",
        To::Row("The platform's own programs"),
    ),
    (
        "crates/krishiv-sandboxd/src/dial.rs",
        To::Local("the sandbox's own check that a port is closed to it; it sends nothing"),
    ),
    (
        "crates/krishiv-sandboxd/src/listen.rs",
        To::Local("a route lookup; it sends nothing"),
    ),
    ("crates/platformd/src/compute_loop.rs", To::Row("Computes")),
    (
        "crates/platformd/src/lineage_export/sender.rs",
        To::Row("Lineage receiver"),
    ),
    (
        "crates/platformd/src/probe.rs",
        To::Local("its own health listener"),
    ),
    (
        "crates/platformd/src/s3_transport.rs",
        To::Row("Object store"),
    ),
    (
        "crates/platformd/src/serve/features/webhooks.rs",
        To::Row("Webhooks"),
    ),
    (
        "crates/platformd/src/webhook_sender.rs",
        To::Row("Webhooks"),
    ),
];

/// What one file has.
#[derive(Debug, Default, PartialEq, Eq)]
struct Found {
    /// The line and name of each way to open a connection.
    opens: Vec<(usize, String)>,
    /// The line and name of each renamed type.
    renames: Vec<(usize, String)>,
}

fn read(text: &str) -> Result<Found, String> {
    let tokens: TokenStream = text.parse().map_err(|e| format!("does not lex: {e}"))?;
    let mut found = Found::default();
    walk(&tokens.into_iter().collect::<Vec<_>>(), &mut found);
    Ok(found)
}

fn ident(token: Option<&TokenTree>) -> Option<String> {
    match token {
        Some(TokenTree::Ident(i)) => Some(i.to_string()),
        _ => None,
    }
}

/// Whether the attribute is exactly `cfg(test)`.
fn is_test_only(attribute: &TokenTree) -> bool {
    let text: String = attribute.to_string().split_whitespace().collect();
    text == "[cfg(test)]"
}

/// Whether the name `Client` is in the path or the `use` tree that starts at these tokens.
fn takes_client(tokens: &[TokenTree]) -> bool {
    for token in tokens {
        match token {
            TokenTree::Punct(p) if p.as_char() == ':' => {}
            TokenTree::Ident(i) if i == "Client" => return true,
            TokenTree::Ident(_) => {}
            TokenTree::Group(group) if group.delimiter() == Delimiter::Brace => {
                return names_client(group.stream());
            }
            _ => return false,
        }
    }
    false
}

fn names_client(tree: TokenStream) -> bool {
    tree.into_iter().any(|token| match token {
        TokenTree::Ident(i) => i == "Client",
        TokenTree::Group(group) => names_client(group.stream()),
        _ => false,
    })
}

/// The function of the path that goes on at `at`: `connect` in `::connect` and in `::<Postgres>::connect`.
fn called(tokens: &[TokenTree], at: usize) -> Option<String> {
    let path = |at| is_punct(tokens.get(at), ':') && is_punct(tokens.get(at + 1), ':');
    if !path(at) {
        return None;
    }
    let mut next = at + 2;
    if is_punct(tokens.get(next), '<') {
        let mut depth = 0_usize;
        loop {
            let token = tokens.get(next)?;
            // The `>` of an `->` closes nothing.
            if is_punct(Some(token), '<') {
                depth += 1;
            } else if is_punct(Some(token), '>') && !is_punct(tokens.get(next - 1), '-') {
                depth -= 1;
            }
            next += 1;
            if depth == 0 {
                break;
            }
        }
        if !path(next) {
            return None;
        }
        next += 2;
    }
    ident(tokens.get(next))
}

fn walk(tokens: &[TokenTree], found: &mut Found) {
    let mut at = 0;
    while let Some(token) = tokens.get(at) {
        if is_punct(Some(token), '#')
            && let Some(attribute @ TokenTree::Group(group)) = tokens.get(at + 1)
            && group.delimiter() == Delimiter::Bracket
        {
            at += 2;
            if is_test_only(attribute) {
                at = past_item(tokens, at);
            }
            continue;
        }
        match token {
            TokenTree::Group(group) => {
                walk(&group.stream().into_iter().collect::<Vec<_>>(), found);
            }
            TokenTree::Ident(name) => {
                let name = name.to_string();
                let line = line_of(token);
                let called = called(tokens, at + 1);
                if NAMES.contains(&name.as_str()) {
                    found.opens.push((line, name.clone()));
                } else if name == OUTBOUND && takes_client(tokens.get(at + 1..).unwrap_or_default())
                {
                    found.opens.push((line, format!("{OUTBOUND}::Client")));
                } else if let Some(function) = called
                    && CALLS
                        .iter()
                        .any(|(of, start)| *of == name && function.starts_with(start))
                {
                    found.opens.push((line, format!("{name}::{function}")));
                }
                let watched = name == OUTBOUND || CALLS.iter().any(|(of, _)| *of == name);
                if watched
                    && ident(tokens.get(at + 1)).as_deref() == Some("as")
                    && ident(tokens.get(at + 2)).is_some_and(|to| to != "_")
                {
                    found.renames.push((line, name));
                }
            }
            _ => {}
        }
        at += 1;
    }
}

/// Whether the file is product code of a crate that ships.
fn is_read(path: &str) -> bool {
    let Some((name, file)) = path
        .strip_prefix("crates/")
        .and_then(|rest| rest.split_once("/src/"))
    else {
        return false;
    };
    let test_crate = name.ends_with("-testkit")
        || name.ends_with("-ext-tests")
        || name.ends_with("-conformance");
    let test_file = file.split('/').any(|part| part == "tests")
        || file == "tests.rs"
        || file.ends_with("/tests.rs")
        || file.ends_with("_tests.rs");
    !test_crate && !test_file && Path::new(file).extension().is_some_and(|e| e == "rs")
}

/// The first column of each row of the page's tables.
fn rows(page: &str) -> BTreeSet<&str> {
    page.lines()
        .filter_map(|line| line.strip_prefix("| ")?.split_once(" |"))
        .map(|(first, _)| first.trim())
        .collect()
}

/// The errors of a tree: what each file has, against the list and the page.
fn compare(files: &BTreeMap<String, Found>, openers: &[(&str, To)], page: &str) -> Vec<String> {
    let mut errors = Vec::new();
    let rows = rows(page);
    for (path, found) in files {
        for (line, name) in &found.renames {
            errors.push(format!(
                "{path}:{line}: `{name}` is renamed, so its calls are not seen; use its own name"
            ));
        }
        if openers.iter().any(|(listed, _)| listed == path) {
            continue;
        }
        for (line, name) in &found.opens {
            errors.push(format!(
                "{path}:{line}: `{name}` can open a connection, and the file is not in OPENERS of \
                 xtask/src/outbound_calls.rs. The platform connects only where an admin's settings send it: use \
                 krishiv-platform-outbound, add the setting and its row to {PAGE}, then the file to the list"
            ));
        }
    }
    for (path, to) in openers {
        if files.get(*path).is_none_or(|found| found.opens.is_empty()) {
            errors.push(format!(
                "{path}: is in OPENERS and opens no connection; remove it from the list"
            ));
        }
        if let To::Row(row) = to
            && !rows.contains(row)
        {
            errors.push(format!("{path}: {PAGE} has no row `{row}`"));
        }
    }
    errors
}

/// `cargo xtask outbound-calls`.
pub(crate) fn outbound_calls(root: &Path) -> Result<(), Vec<String>> {
    let mut errors = Vec::new();
    let mut files = BTreeMap::new();
    for path in tracked(root)?.into_iter().filter(|p| is_read(p)) {
        let found = std::fs::read_to_string(root.join(&path))
            .map_err(|e| e.to_string())
            .and_then(|text| read(&text));
        match found {
            Ok(found) => {
                files.insert(path, found);
            }
            Err(e) => errors.push(format!("{path}: {e}")),
        }
    }
    let page =
        std::fs::read_to_string(root.join(PAGE)).map_err(|e| vec![format!("{PAGE}: {e}")])?;
    errors.extend(compare(&files, OPENERS, &page));
    if errors.is_empty() {
        println!("outbound-calls: ok");
        Ok(())
    } else {
        Err(errors)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;

    use super::{Found, To, compare, is_read, outbound_calls, read};

    fn opens(text: &str) -> Vec<String> {
        read(text)
            .unwrap_or_else(|e| unreachable!("{e}"))
            .opens
            .into_iter()
            .map(|(line, name)| format!("{line}: {name}"))
            .collect()
    }

    #[test]
    fn each_way_to_open_a_connection_is_found() {
        for (text, name) in [
            (
                "fn f() { tokio::net::TcpStream::connect(a); }",
                "TcpStream::connect",
            ),
            (
                "fn f() { TcpStream::connect_timeout(a, b); }",
                "TcpStream::connect_timeout",
            ),
            (
                "fn f() { select! { x = TcpStream::connect(a) => x } }",
                "TcpStream::connect",
            ),
            ("fn f() { tokio::net::lookup_host(a); }", "lookup_host"),
            ("fn f() { a.to_socket_addrs(); }", "to_socket_addrs"),
            (
                "fn f() { Endpoint::from_shared(a); }",
                "Endpoint::from_shared",
            ),
            (
                "fn f() { PgConnection::connect_with(a); }",
                "PgConnection::connect_with",
            ),
            ("use reqwest::Client;", "reqwest"),
            ("use hyper_rustls::ConfigBuilderExt;", "hyper_rustls"),
            ("fn f() { quinn::connect(a); }", "quinn"),
            ("fn f() { Endpoint::client(a); }", "Endpoint::client"),
            ("fn f() { Channel::connect(a); }", "Channel::connect"),
            ("fn f() { Pool::connect_lazy(a); }", "Pool::connect_lazy"),
            ("fn f() { Socket::connect(a); }", "Socket::connect"),
            ("fn f() { Pool::<Postgres>::connect(a); }", "Pool::connect"),
            (
                "fn f() { Pool::<A<B>, fn() -> C>::connect_with(a); }",
                "Pool::connect_with",
            ),
            (
                "use krishiv_platform_outbound::{Rules, client::{Client, Limits}};",
                "krishiv_platform_outbound::Client",
            ),
            (
                "fn f() { krishiv_platform_outbound::Client::new(a); }",
                "krishiv_platform_outbound::Client",
            ),
            (
                "#[cfg(not(test))] fn f() { UdpSocket::bind(a); }",
                "UdpSocket",
            ),
        ] {
            assert_eq!(opens(text), [format!("1: {name}")], "{text}");
        }
    }

    #[test]
    fn accepting_a_connection_and_test_code_are_not_openers() {
        for text in [
            "fn f(s: TcpStream) { TcpListener::bind(a); UnixStream::connect(p); }",
            "use krishiv_platform_outbound::{Egress, Rules}; use other::Client;",
            "fn f() { krishiv_platform_outbound::webhook(a); let c: Client = b; }",
            "#[cfg(test)] mod tests { fn f() { TcpStream::connect(a); } }",
            "/// `TcpStream::connect` and reqwest\nfn f() { g(\"reqwest\"); }",
        ] {
            assert_eq!(opens(text), Vec::<String>::new(), "{text}");
        }
    }

    #[test]
    fn a_renamed_type_is_refused() {
        let found =
            read("use tokio::net::TcpStream as Stream;").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(found.renames, [(1, "TcpStream".to_owned())]);
        let files = BTreeMap::from([("crates/a/src/b.rs".to_owned(), found)]);
        assert_eq!(compare(&files, &[], "").len(), 1);
        for (text, name) in [
            ("use kube::Config as KubeConfig;", "Config"),
            ("use kube::{Client as Kube, Api};", "Client"),
            ("use std::net as sockets;", "net"),
            (
                "use krishiv_platform_outbound as outbound;",
                "krishiv_platform_outbound",
            ),
        ] {
            let found = read(text).unwrap_or_else(|e| unreachable!("{e}"));
            assert_eq!(found.renames, [(1, name.to_owned())], "{text}");
        }
        let unnamed = read("use a::Client as _;").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(unnamed.renames, []);
    }

    #[test]
    fn the_list_the_code_and_the_page_agree() {
        let open = || Found {
            opens: vec![(3, "reqwest".to_owned())],
            renames: Vec::new(),
        };
        let files = BTreeMap::from([("a".to_owned(), open()), ("b".to_owned(), Found::default())]);
        let page = "| Goes to | Setting |\n|---|---|\n| Database | x |\n";
        assert_eq!(
            compare(&files, &[("a", To::Row("Database"))], page),
            Vec::<String>::new()
        );
        let unlisted = compare(&files, &[], page);
        assert!(
            matches!(&unlisted[..], [e] if e.starts_with("a:3: `reqwest`")),
            "{unlisted:?}"
        );
        let stale = compare(
            &files,
            &[
                ("a", To::Outbound),
                ("b", To::Local("x")),
                ("c", To::Local("x")),
            ],
            page,
        );
        assert_eq!(stale.len(), 2, "{stale:?}");
        let no_row = compare(&files, &[("a", To::Row("Webhooks"))], page);
        assert_eq!(no_row, ["a: docs/privacy.md has no row `Webhooks`"]);
    }

    #[test]
    fn only_product_code_is_read() {
        for path in [
            "crates/a/src/b.rs",
            "crates/a/src/b/tests_of.rs",
            "crates/a/src/bin/c.rs",
        ] {
            assert!(is_read(path), "{path}");
        }
        for path in [
            "crates/a/tests/b.rs",
            "crates/a/src/tests.rs",
            "crates/a/src/b/tests/c.rs",
            "crates/a/src/b_tests.rs",
            "crates/krishiv-platform-testkit/src/lib.rs",
            "crates/a/src/b.sql",
            "xtask/src/main.rs",
        ] {
            assert!(!is_read(path), "{path}");
        }
    }

    #[test]
    fn this_repository_passes() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        assert_eq!(outbound_calls(&root), Ok(()));
    }
}
