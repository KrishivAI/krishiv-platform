// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! What a check of a backend's host found, for `krishiv doctor`: a stable name, a state, the reason in plain words
//! and the fix.
//!
//! A check that could not run is a [`CheckState::Warning`], never ok. A check only explains: where the isolation of
//! sandboxes is missing, the backend itself refuses to start them. The reason and the fix name no secret, and no path
//! outside the system's own folders (a path can name a person).

/// The folders whose paths are the same on every machine, and so name nobody.
const SYSTEM: [&str; 8] = [
    "/dev",
    "/etc",
    "/proc",
    "/run/docker.sock",
    "/sys",
    "/usr",
    "/var/lib/docker",
    "/var/run/docker.sock",
];

/// What a check came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckState {
    /// Nothing to do.
    Ok,
    /// Something is weaker than it can be, or the check could not run.
    Warning,
    /// Sandboxes do not start, or the isolation is not there, until it is fixed.
    Failure,
}

impl CheckState {
    /// The word for output that programs read.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Warning => "warning",
            Self::Failure => "failure",
        }
    }
}

/// The result of one check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    /// A name that stays the same between versions, such as `sandbox.docker.engine`.
    pub name: &'static str,
    /// What the check came to.
    pub state: CheckState,
    /// What was found, in plain words.
    pub reason: String,
    /// What to do about it; none when there is nothing to do.
    pub fix: Option<String>,
}

impl Check {
    /// A check that found nothing to do.
    #[must_use]
    pub fn ok(name: &'static str, reason: &str) -> Self {
        Self {
            name,
            state: CheckState::Ok,
            reason: without_paths(reason),
            fix: None,
        }
    }

    /// A check that found something weaker than it can be, or that could not run.
    #[must_use]
    pub fn warning(name: &'static str, reason: &str, fix: &str) -> Self {
        Self {
            state: CheckState::Warning,
            fix: Some(without_paths(fix)),
            ..Self::ok(name, reason)
        }
    }

    /// A check that found what keeps sandboxes from starting, or from being kept apart.
    #[must_use]
    pub fn failure(name: &'static str, reason: &str, fix: &str) -> Self {
        Self {
            state: CheckState::Failure,
            ..Self::warning(name, reason, fix)
        }
    }
}

/// `text` with every absolute path outside the system's folders replaced. A `/` inside a word, as in an address range
/// or the name of an image, starts no path. A path ends at white space, a quote or one of `,;:)`; one outside the system's
/// folders that a quote opens is hidden up to that quote, whatever it holds.
fn without_paths(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut before: Option<char> = None;
    while let Some(next) = rest.chars().next() {
        // The two of an address with a scheme: a path can follow them (`unix:///run/x.sock`), or a host.
        if before == Some(':') && rest.starts_with("//") {
            out.push_str("//");
            rest = rest.get(2..).unwrap_or_default();
            before = (!rest.starts_with('/')).then_some('/');
            continue;
        }
        let starts =
            next == '/' && !before.is_some_and(|c| c.is_alphanumeric() || "/._-".contains(c));
        if starts {
            let word = rest
                .find(|c: char| c.is_whitespace() || "'\"`,;:)".contains(c))
                .unwrap_or(rest.len());
            let shown = rest
                .get(..word)
                .is_some_and(|path| path == "/" || system(path));
            // The quote only ever hides more: what a system path is followed by, inside quotes, is still read.
            let end = before
                .filter(|c| !shown && "'\"`".contains(*c))
                .and_then(|quote| rest.find(quote))
                .unwrap_or(word);
            let tail = rest.get(end..).filter(|_| !shown).map_or(0, spaced_tail);
            let (path, after) = rest.split_at(end + tail);
            out.push_str(if shown { path } else { "(a path)" });
            before = path.chars().next_back();
            rest = after;
        } else {
            out.push(next);
            before = Some(next);
            rest = rest.get(next.len_utf8()..).unwrap_or_default();
        }
    }
    out
}

/// How much of `after`, the text behind a path, still belongs to it: a name in it may have spaces. It goes as far as the
/// last word that a `/` leads on from, before a path of its own. Hiding a word too many is better than showing a name.
fn spaced_tail(after: &str) -> usize {
    if !after.starts_with(' ') {
        return 0;
    }
    let end = after
        .find(|c: char| "'\"`,;:)\n".contains(c))
        .unwrap_or(after.len());
    let segment = after.get(..end).unwrap_or_default();
    let own = segment.find(" /").unwrap_or(segment.len());
    let segment = segment.get(..own).unwrap_or_default();
    segment.rfind('/').map_or(0, |slash| {
        let rest = segment.get(slash..).unwrap_or_default();
        rest.find(char::is_whitespace)
            .map_or(segment.len(), |space| slash + space)
    })
}

/// Whether `path` is in one of the system's folders, and stays there.
fn system(path: &str) -> bool {
    !path.contains("..")
        && SYSTEM.iter().any(|folder| {
            path.strip_prefix(folder)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_outside_the_system_is_not_shown() {
        for (text, shown) in [
            ("no /srv/ada/agent here", "no (a path) here"),
            ("/srv/ada: not found", "(a path): not found"),
            ("at \"/srv/ada/x\", gone", "at \"(a path)\", gone"),
            ("unix=/srv/ada/docker.sock", "unix=(a path)"),
            ("/etc/../srv/ada", "(a path)"),
            ("/etcetera/ada", "(a path)"),
            ("/etc/docker/daemon.json", "/etc/docker/daemon.json"),
            (
                "/var/run/docker.sock refused",
                "/var/run/docker.sock refused",
            ),
            ("allow 10.9.0.0/16", "allow 10.9.0.0/16"),
            ("ghcr.io/a/b@sha256:00", "ghcr.io/a/b@sha256:00"),
            (
                "https://docs.docker.com/engine/",
                "https://docs.docker.com/engine/",
            ),
            ("the folder /", "the folder /"),
            ("Überall /home/é", "Überall (a path)"),
            ("no /srv/Team Ada/agent here", "no (a path) here"),
            (
                "\"/srv/Team Ada\" cannot be used",
                "\"(a path)\" cannot be used",
            ),
            ("/srv/a /etc/hosts", "(a path) /etc/hosts"),
            (
                "exec '/usr/bin/runsc --root /home/runner/runsc' failed",
                "exec '/usr/bin/runsc --root (a path)' failed",
            ),
            (
                "'/etc/hosts and\n/home/ada' gone",
                "'/etc/hosts and\n(a path)' gone",
            ),
        ] {
            assert_eq!(without_paths(text), shown, "{text}");
        }
    }

    #[test]
    fn the_reason_and_the_fix_are_both_cleaned() {
        let check = Check::failure("sandbox.test", "at /home/ada", "remove /home/ada");
        assert_eq!(check.state.as_str(), "failure");
        assert_eq!(check.reason, "at (a path)");
        assert_eq!(check.fix.as_deref(), Some("remove (a path)"));
        assert_eq!(Check::ok("sandbox.test", "fine").fix, None);
        assert_eq!(
            Check::warning("sandbox.test", "weak", "do it").state,
            CheckState::Warning
        );
    }

    #[test]
    fn a_path_after_a_scheme_is_replaced_and_a_host_is_not() {
        for (text, want) in [
            ("at unix:///srv/some/docker.sock", "at unix://(a path)"),
            ("at unix:/srv/some/docker.sock", "at unix:(a path)"),
            ("at unix:///run/docker.sock", "at unix:///run/docker.sock"),
            ("at tcp://10.0.0.1:2376/v1", "at tcp://10.0.0.1:2376/v1"),
            ("ends with a scheme ://", "ends with a scheme ://"),
        ] {
            assert_eq!(without_paths(text), want);
        }
    }
}
