// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The checks on what a person names: the repository's address, a branch, a folder and the files of a copy. No
//! message quotes the text it refuses: an address may hold a password.

use std::net::Ipv4Addr;

use krishiv_platform_types::{ApiError, ErrorCode};
use url::{Host, Url};

use crate::common::{invalid, refused};

/// The most bytes of a folder name.
const FOLDER_BYTES: usize = 100;
/// The most bytes of a path in a copy.
const PATH_BYTES: usize = 1024;
/// The most files one request names.
const PATHS: usize = 1000;

/// A repository's address, checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RepoUrl {
    /// The address, written the standard way.
    pub(crate) text: String,
    /// The host, with the port when it is not 443.
    pub(crate) host: String,
    /// The last part of the path without `.git`.
    pub(crate) name: String,
}

/// Whether the host is the service's own machine or its link, such as a cloud's metadata address. No repository is
/// there. A private address is not refused: a self-hosted Git server often has one. The name is not resolved here.
fn this_machine(host: &Host<&str>) -> bool {
    let v4 = |ip: Ipv4Addr| ip.is_loopback() || ip.is_link_local() || ip.is_unspecified();
    match host {
        Host::Domain(name) => {
            let name = name.trim_end_matches('.');
            name == "localhost" || name.ends_with(".localhost")
        }
        Host::Ipv4(ip) => v4(*ip),
        Host::Ipv6(ip) => match ip.to_ipv4_mapped() {
            Some(mapped) => v4(mapped),
            None => ip.is_loopback() || ip.is_unicast_link_local() || ip.is_unspecified(),
        },
    }
}

/// Reads a repository's address.
pub(crate) fn repo_url(text: &str) -> Result<RepoUrl, ApiError> {
    let not_https = || {
        refused(
            ErrorCode::InvalidRequest,
            "KRISHIV_GIT_URL_NOT_HTTPS",
            "The repository's address must start with https://.",
        )
    };
    let bad = |problem| {
        invalid(
            "The repository's address is not valid.",
            "repo_url",
            problem,
        )
    };
    let url = match Url::parse(text) {
        Ok(url) => url,
        // `git@host:path` and a bare path are no URL at all.
        Err(_)
            if text
                .get(..8)
                .is_some_and(|start| start.eq_ignore_ascii_case("https://")) =>
        {
            return Err(bad("not an address"));
        }
        Err(_) => return Err(not_https()),
    };
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(refused(
            ErrorCode::InvalidRequest,
            "KRISHIV_GIT_URL_HAS_CREDENTIALS",
            "The repository's address must have no user, password, query or fragment. Keep the credential in a secret.",
        ));
    }
    if url.scheme() != "https" {
        return Err(not_https());
    }
    if url.host().is_some_and(|host| this_machine(&host)) {
        return Err(bad("no host that the service connects to"));
    }
    let host = match (url.host_str(), url.port()) {
        (Some(host), Some(port)) => format!("{host}:{port}"),
        (Some(host), None) => host.to_owned(),
        (None, _) => return Err(bad("no host")),
    };
    let path = url.path().trim_end_matches('/');
    let last = path.rsplit('/').next().unwrap_or_default();
    let name = last.strip_suffix(".git").unwrap_or(last).to_owned();
    if name.is_empty() {
        return Err(bad("no repository in it"));
    }
    if path.contains('@') {
        return Err(bad("an @ in the path"));
    }
    let text = format!("https://{host}{path}");
    if text.len() > 2048 {
        return Err(bad("longer than 2,048 bytes"));
    }
    Ok(RepoUrl { text, host, name })
}

/// Checks a branch by Git's own rules for a name.
pub(crate) fn branch(name: &str) -> Result<(), ApiError> {
    let fits = !name.is_empty()
        && name.len() <= 255
        && name != "@"
        && name != "HEAD"
        && !name.starts_with('-')
        && !name.ends_with('.')
        && !name.contains("..")
        && !name.contains("@{")
        && !name
            .chars()
            .any(|c| c.is_control() || " ~^:?*[\\".contains(c))
        && name.split('/').all(|part| {
            !part.is_empty()
                && !part.starts_with('.')
                && !std::path::Path::new(part)
                    .extension()
                    .is_some_and(|end| end == "lock")
        });
    if fits {
        Ok(())
    } else {
        Err(invalid(
            "The branch's name is not valid.",
            "branch",
            "not a name that Git takes",
        ))
    }
}

/// Checks a folder's name: one name, no path.
pub(crate) fn folder(name: &str) -> Result<(), ApiError> {
    if name.len() > FOLDER_BYTES {
        return Err(refused(
            ErrorCode::InvalidRequest,
            "KRISHIV_GIT_FOLDER_NAME_TOO_LONG",
            "The folder's name may have at most 100 bytes.",
        ));
    }
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.eq_ignore_ascii_case(".git")
        || name != name.trim()
        || name
            .chars()
            .any(|c| c.is_control() || c == '/' || c == '\\')
    {
        return Err(invalid(
            "The folder's name is not valid.",
            "folder",
            "must be one name without a slash",
        ));
    }
    Ok(())
}

/// Checks the files a request names: some, each once, each a path inside the folder and none of Git's own.
/// A name may start with `-`, so a runner passes paths to Git after `--`.
pub(crate) fn paths(paths: &[String]) -> Result<(), ApiError> {
    let bad = |problem| invalid("The list of files is not valid.", "paths", problem);
    if paths.is_empty() {
        return Err(bad("name at least one file"));
    }
    if paths.len() > PATHS {
        return Err(bad("more than 1,000 files"));
    }
    let mut seen = std::collections::HashSet::with_capacity(paths.len());
    for path in paths {
        if path.len() > PATH_BYTES
            || path.chars().any(char::is_control)
            || path
                .split('/')
                .any(|part| matches!(part, "" | "." | "..") || part.eq_ignore_ascii_case(".git"))
        {
            return Err(bad("not a path in the copy's folder"));
        }
        if !seen.insert(path) {
            return Err(bad("the same file twice"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![expect(clippy::unwrap_used, reason = "test code")]

    use super::{branch, folder, paths, repo_url};

    fn class(text: &str) -> Option<String> {
        let error = repo_url(text).unwrap_err();
        assert!(!format!("{error:?}").contains("hunter2"), "{error:?}");
        error.class().map(str::to_owned)
    }

    #[test]
    fn an_address_is_written_the_standard_way() {
        let url = repo_url("HTTPS://Git.Example.com:443/team/Sales.git/").unwrap();
        assert_eq!(url.text, "https://git.example.com/team/Sales.git");
        assert_eq!(url.host, "git.example.com");
        assert_eq!(url.name, "Sales");
        let url = repo_url("https://git.example.com:8443/sales").unwrap();
        assert_eq!(url.host, "git.example.com:8443");
    }

    #[test]
    fn an_address_with_a_credential_or_another_scheme_is_refused() {
        for text in [
            "https://ann:hunter2@git.example.com/a",
            "https://hunter2@git.example.com/a",
            "https://git.example.com/a?token=hunter2",
            "https://git.example.com/a#hunter2",
        ] {
            assert_eq!(
                class(text).as_deref(),
                Some("KRISHIV_GIT_URL_HAS_CREDENTIALS"),
                "{text}"
            );
        }
        for text in [
            "http://git.example.com/a",
            "git@git.example.com:a/b",
            "/srv/a",
        ] {
            assert_eq!(
                class(text).as_deref(),
                Some("KRISHIV_GIT_URL_NOT_HTTPS"),
                "{text}"
            );
        }
        for text in [
            "https://",
            "https://git.example.com",
            "https://git.example.com/a@b",
        ] {
            assert_eq!(class(text), None, "{text}");
        }
    }

    #[test]
    fn an_address_of_this_machine_or_its_link_is_refused() {
        for host in [
            "localhost",
            "a.LOCALHOST.",
            "127.0.0.1",
            "0.0.0.0",
            "169.254.169.254",
            "[::1]",
            "[fe80::1]",
            "[::ffff:127.0.0.1]",
        ] {
            assert!(repo_url(&format!("https://{host}/a")).is_err(), "{host}");
        }
        for host in ["10.0.0.5", "192.168.1.2", "git.corp.internal"] {
            assert!(repo_url(&format!("https://{host}/a")).is_ok(), "{host}");
        }
    }

    #[test]
    fn a_branch_follows_the_rules_of_git() {
        for name in ["main", "feature/a-b", "v1.2", "é"] {
            branch(name).unwrap();
        }
        for name in [
            "",
            "-x",
            "a..b",
            "a b",
            "a/",
            "/a",
            "a//b",
            ".a",
            "a/.b",
            "a.lock",
            "a.",
            "@",
            "a@\u{7b}b",
            "a:b",
            "a\nb",
            "HEAD",
        ] {
            assert!(branch(name).is_err(), "{name:?}");
        }
    }

    #[test]
    fn a_folder_is_one_name_and_a_path_stays_inside() {
        folder("sales").unwrap();
        for name in ["", ".", "..", ".Git", "a/b", "a\\b", " a", "a\n"] {
            assert!(folder(name).is_err(), "{name:?}");
        }
        assert!(folder(&"a".repeat(101)).is_err());
        paths(&["a/b.py".to_owned(), ".gitignore".to_owned()]).unwrap();
        for list in [
            vec![],
            vec!["../a"],
            vec!["/a"],
            vec!["a//b"],
            vec!["a", "a"],
            vec![".git/config"],
            vec!["a/.GIT/hooks/pre-commit"],
            vec!["a\nb"],
        ] {
            let list: Vec<String> = list.into_iter().map(str::to_owned).collect();
            assert!(paths(&list).is_err(), "{list:?}");
        }
    }
}
