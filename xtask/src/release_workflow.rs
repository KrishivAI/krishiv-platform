// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The inert-release rule: while the repository is private, `release-bundle.yml` keeps a bundle as a workflow artifact
//! and nothing else. Two layers. The first is structural and decides: started by `workflow_dispatch` only, a top-level
//! `permissions: {}`, every permission `read` or `none`, runners from a list naming the release runner, actions from a
//! list and pinned by commit, no secret and no job token but the one read-only `GH_TOKEN` line. The second is a list of
//! publishing commands, matched on every line that is not a comment, of the workflow and of the bundle script it runs.
//! The YAML is read as a strict line-based subset: a form the reader does not know fails the rule instead of passing it.

/// The runners a release job may run on: the dedicated release runner only (decision B). Its jobs start from a
/// clean workspace and build in a pinned container; the runner takes no PR job (RELEASING.md "Before a tag", row
/// 1).
pub(crate) const RELEASE_RUNNERS: &[&str] = &[crate::policy::RELEASE_RUNNER];

/// The only `runs-on` value that is not an image: it is checked through every `runner:` of the matrix.
const MATRIX_RUNNER: &str = "${{ matrix.runner }}";

/// Actions a release workflow may use, each pinned by a full commit SHA.
pub(crate) const ACTIONS: &[&str] = &[
    "actions/checkout",
    "actions/upload-artifact",
    "actions/download-artifact",
    "step-security/harden-runner",
];

/// The one line that may name the job token. The permission rule keeps that token read-only; it lets
/// `release-check` read the commit's check runs (`checks: read`).
const TOKEN_LINE: &str = "gh_token: ${{ github.token }}";

/// Text that publishes, tags or signs, matched on a lower-cased line with its blanks collapsed.
const PUBLISHING: &[&str] = &[
    "action-gh-release",
    "create-release",
    "attest-build-provenance",
    "attest-sbom",
    "cosign",
    "gh-pages",
    "api.github.com",
    "uploads.github.com",
];

/// A command and the arguments after it that publish, tag or log in to a registry. An empty list means the
/// command has no place in a release at all.
const COMMANDS: &[(&str, &[&str])] = &[
    ("cargo", &["publish", "login", "owner", "yank"]),
    ("docker", &["push", "login"]),
    ("podman", &["push", "login"]),
    ("buildah", &["push", "login"]),
    ("nerdctl", &["push", "login"]),
    ("skopeo", &["copy", "login"]),
    ("helm", &["push", "registry"]),
    ("oras", &["push", "login"]),
    ("crane", &["push", "copy", "cp", "auth"]),
    ("npm", &["publish"]),
    ("pnpm", &["publish"]),
    ("yarn", &["publish", "npm"]),
    ("twine", &["upload"]),
    ("maturin", &["publish", "upload"]),
    ("git", &["push", "tag"]),
    ("gh", &[]),
];

/// The second layer on one line: the publishing commands it holds. Every word counts, quoted or not, so a
/// quoted ` #` or doubled blanks do not hide one.
fn publishing(line: &str) -> Vec<String> {
    let lower = line.to_ascii_lowercase();
    let collapsed = lower.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut found: Vec<String> = PUBLISHING
        .iter()
        .filter(|p| collapsed.contains(*p))
        .map(|p| (*p).to_owned())
        .collect();
    let words: Vec<&str> = lower
        .split(|c: char| c.is_whitespace() || ";|&()'\"`${}<>\\".contains(c))
        .filter(|w| !w.is_empty())
        .collect();
    for (i, word) in words.iter().enumerate() {
        let command = word.rsplit('/').next().unwrap_or(word);
        for (name, verbs) in COMMANDS {
            if command != *name {
                continue;
            }
            if verbs.is_empty() {
                found.push((*name).to_owned());
            } else if let Some(v) = words[i + 1..].iter().find(|w| verbs.contains(w)) {
                found.push(format!("{name} {v}"));
            }
        }
    }
    found
}

/// The line without a trailing comment: a ` #` outside quotes starts one. Inside double quotes a backslash escapes
/// the next character, so `"echo \" #\""` is one value (CodeRabbit 4e03512); in single quotes `''` reopens.
pub(crate) fn strip_comment(line: &str) -> &str {
    let mut quote: Option<char> = None;
    let mut prev = ' ';
    let mut escaped = false;
    for (i, c) in line.char_indices() {
        match quote {
            Some('"') if escaped => escaped = false,
            Some('"') if c == '\\' => escaped = true,
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == '"' || c == '\'' => quote = Some(c),
            None if c == '#' && prev.is_whitespace() => return line[..i].trim_end(),
            None => {}
        }
        prev = c;
    }
    line.trim_end()
}

/// A value without its surrounding quotes.
pub(crate) fn unquote(v: &str) -> &str {
    let v = v.trim();
    for q in ['"', '\''] {
        if let Some(inner) = v.strip_prefix(q).and_then(|r| r.strip_suffix(q)) {
            return inner;
        }
    }
    v
}

/// One line of the YAML subset: the indent its key sits at, the key (`None` for a plain list item), the value
/// with its comment cut.
pub(crate) struct YamlLine<'a> {
    /// The 1-based line number.
    pub(crate) n: usize,
    /// The key's column (a list item's key sits two columns right of its `-`).
    pub(crate) indent: usize,
    /// The key, unquoted.
    pub(crate) key: Option<&'a str>,
    /// The value after `key:` (or the item), trimmed, comment cut.
    pub(crate) value: &'a str,
    /// The whole line, for the second layer.
    pub(crate) raw: &'a str,
    /// A line inside a block scalar (`run: |`): its text is a script, not YAML.
    pub(crate) scalar: bool,
    /// A list item (`- ...`).
    pub(crate) item: bool,
}

/// The lines of a YAML text that are not blank or full-line comments, in the subset's terms.
pub(crate) fn yaml_lines(text: &str) -> Vec<YamlLine<'_>> {
    let mut out = Vec::new();
    let mut block: Option<usize> = None;
    for (i, raw) in text.lines().enumerate() {
        let trimmed = raw.trim_start();
        let indent = raw.len() - trimmed.len();
        if trimmed.is_empty() {
            // Inside a block scalar a blank line is text: it ends the command before it, in a folded `>` block too
            // (YAML keeps it as a line break; CodeRabbit 4e03512). It never ends the block.
            if block.is_some() {
                out.push(YamlLine {
                    n: i + 1,
                    indent,
                    key: None,
                    value: "",
                    raw,
                    scalar: true,
                    item: false,
                });
            }
            continue;
        }
        if let Some(k) = block {
            if indent > k {
                if !trimmed.starts_with('#') {
                    out.push(YamlLine {
                        n: i + 1,
                        indent,
                        key: None,
                        value: trimmed.trim_end(),
                        raw,
                        scalar: true,
                        item: false,
                    });
                }
                continue;
            }
            block = None;
        }
        if trimmed.starts_with('#') {
            continue;
        }
        let (indent, body, item) = match trimmed.strip_prefix("- ") {
            Some(rest) => (indent + 2, rest.trim_start(), true),
            None if trimmed == "-" => (indent + 2, "", true),
            None => (indent, trimmed, false),
        };
        let body = strip_comment(body);
        let (key, value) = match body.split_once(": ") {
            Some((k, v)) if is_key(k) => (Some(unquote(k)), v.trim()),
            _ => match body.strip_suffix(':') {
                Some(k) if is_key(k) => (Some(unquote(k)), ""),
                _ => (None, body),
            },
        };
        if key.is_some() && (value.starts_with('|') || value.starts_with('>')) {
            block = Some(indent);
        }
        out.push(YamlLine {
            n: i + 1,
            indent,
            key,
            value,
            raw,
            scalar: false,
            item,
        });
    }
    out
}

/// A mapping key of the subset: a plain word (letters, digits, `_`, `-`, `.`) or a quoted one.
fn is_key(k: &str) -> bool {
    let k = unquote(k);
    !k.is_empty()
        && k.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.')
}

/// The YAML form of a line that the subset does not model, if any: a flow collection (`{`, `[`; only `{}` and the
/// inline list of a top-level `on:` are read), an anchor, alias or tag (`&`, `*`, `!`), a merge key (`<<`), or a
/// line that is neither `key: value` nor a list item.
fn unmodelled(l: &YamlLine<'_>, top_on: bool) -> Option<String> {
    if l.scalar {
        return None;
    }
    let raw_key = l.raw.trim_start().trim_start_matches("- ").trim_start();
    if raw_key.starts_with("<<") {
        return Some("a merge key `<<`".to_owned());
    }
    if l.key.is_none() && !l.item {
        return Some(format!("`{}` is not `key: value`", l.value));
    }
    let v = l.value;
    match v.chars().next() {
        Some('{') if v != "{}" => Some(format!("a flow mapping `{v}`")),
        Some('[') if !(top_on && v.ends_with(']') && !v[1..].contains(['[', '{'])) => {
            Some(format!("a flow sequence `{v}`"))
        }
        Some('&') => Some(format!("an anchor `{v}`")),
        Some('*') => Some(format!("an alias `{v}`")),
        Some('!') => Some(format!("a tag `{v}`")),
        _ => None,
    }
}

/// The expressions of a lower-cased text: what stands between each `${{` and the next `}}`, across line ends
/// (an expression may span lines of a `run: |` block), with the 1-based line it starts and ends on.
fn expressions(lower: &str) -> Vec<(usize, usize, &str)> {
    let mut out = Vec::new();
    let mut rest = lower;
    let mut line = 1;
    while let Some(at) = rest.find("${{") {
        line += rest[..at].matches('\n').count();
        let tail = &rest[at + 3..];
        let end = tail.find("}}").unwrap_or(tail.len());
        let expr = &tail[..end];
        let lines = expr.matches('\n').count();
        out.push((line, line + lines, expr));
        line += lines;
        rest = &tail[end..];
    }
    out
}

/// Whether one lower-cased expression uses the whole `github` context (`toJSON(github)`, `github.*`,
/// `join(github, ..)`). Named fields (`github.ref`) are fine; `github.token` and `github[...]` have their own rule.
fn whole_github(e: &str) -> bool {
    e.match_indices("github").any(|(i, _)| {
        let before = e[..i].chars().next_back();
        let after = &e[i + 6..];
        let word_start = !before.is_some_and(|c| c.is_ascii_alphanumeric() || "_-.".contains(c));
        let continues = after
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
        let field = after
            .strip_prefix('.')
            .and_then(|f| f.chars().next())
            .is_some_and(|c| c.is_ascii_alphabetic());
        word_start && !continues && !field && !after.starts_with('[')
    })
}

/// Whether a lower-cased line uses the whole `github` context inside an expression: `${{ ... }}`, or an `if:`
/// value, which is one without the braces.
fn whole_github_context(lower: &str, is_if: bool) -> bool {
    expressions(lower).iter().any(|(_, _, e)| whole_github(e)) || (is_if && whole_github(lower))
}

/// The characters YAML may read as a line end or that a line-based reader cannot see: a carriage return not
/// followed by a line feed, NEL, the Unicode line and paragraph separators, and every other control character but
/// the line feed (the tab has its own message). One message per line that holds one.
fn hidden_breaks(text: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    for (i, line) in text.split('\n').enumerate() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let bad: Vec<String> = line
            .chars()
            .filter(|&c| c != '\t' && (c.is_control() || c == '\u{2028}' || c == '\u{2029}'))
            .map(|c| format!("U+{:04X}", u32::from(c)))
            .collect();
        if !bad.is_empty() {
            out.push((i + 1, bad.join(", ")));
        }
    }
    out
}

/// The commands that span lines, rebuilt: `lines` gives each line's number, its text (with the indentation that is
/// content: none of a block scalar's own, all of a script's) and whether YAML folds the next line onto it (a folded
/// `>` block). A line ending in an odd number of backslashes continues the command as Bash joins it: the
/// backslash-newline is removed and nothing is put in its place, so `kin\` + `d` is `kind` (CodeRabbit 4e03512). A
/// YAML fold puts one space between the trimmed lines, after a backslash too (`x \ next`: Bash reads an escaped
/// blank); in a folded block only a backslash line followed by one blank line is a continuation. A blank line
/// otherwise ends the command. Only commands of two or more
/// lines are returned (a one-line command is read on its own), with the lines they start and end on.
fn joined_commands<'a>(
    lines: impl IntoIterator<Item = (usize, &'a str, bool)>,
) -> Vec<(usize, usize, String)> {
    let mut out = Vec::new();
    // (first line, last line that added text, pieces, command so far, the previous line ended in a backslash)
    let mut cur: Option<(usize, usize, usize, String, bool)> = None;
    // In a folded block the last line ended in a backslash that YAML kept (see below).
    let mut fold_backslash = false;
    for (n, text, folds) in lines {
        let backslashes = text.len() - text.trim_end_matches('\\').len();
        let odd = backslashes % 2 == 1;
        // YAML folds `x \` and the next text line into `x \ next` (an escaped blank, no continuation), but keeps the
        // line break before one blank line, so `x \`, blank, `next` is a Bash continuation across it (CodeRabbit
        // 2478589).
        if folds
            && std::mem::take(&mut fold_backslash)
            && text.trim().is_empty()
            && let Some((start, end, parts, mut command, _)) = cur.take()
        {
            command.pop();
            cur = Some((start, end, parts + 1, command, true));
            continue;
        }
        // A backslash at the end of a folded line is kept for the fold; elsewhere Bash removes it with the newline.
        let continues = odd && !folds;
        fold_backslash = odd && folds;
        let piece = if continues {
            &text[..text.len() - 1]
        } else {
            text
        };
        let (start, mut end, parts, mut command, glued) =
            cur.take().unwrap_or((n, n, 0, String::new(), false));
        let piece = if glued { piece } else { piece.trim_start() };
        if !glued && !command.is_empty() && !piece.is_empty() {
            command.push(' ');
        }
        if !piece.trim().is_empty() {
            end = n;
        }
        command.push_str(piece);
        if continues || (folds && !piece.trim().is_empty()) {
            cur = Some((start, end, parts + 1, command, continues));
        } else if parts > 0 {
            out.push((start, end, command.trim().to_owned()));
        }
    }
    if let Some((start, end, parts, command, _)) = cur
        && parts > 0
    {
        out.push((start, end, command.trim().to_owned()));
    }
    out
}

/// The commands of a workflow's block scalars that run over several lines (a folded `run: >` block, or lines
/// ending in a backslash), joined, with their first and last line numbers. A line's text keeps the indentation
/// beyond its block's (YAML content; Bash joins it after a backslash).
pub(crate) fn multi_line_commands(lines: &[YamlLine<'_>]) -> Vec<(usize, usize, String)> {
    let mut folded = false;
    let mut block_indent: Option<usize> = None;
    let pieces: Vec<(usize, &str, bool)> = lines
        .iter()
        .map(|l| {
            if l.value.is_empty() && l.scalar {
                (l.n, "", folded)
            } else if l.scalar {
                // The block's own indentation is its first text line's.
                let lead = l.raw.len() - l.raw.trim_start().len();
                let own = *block_indent.get_or_insert(lead);
                (l.n, &l.raw[lead.min(own)..], folded)
            } else {
                folded = l.value.starts_with('>');
                block_indent = None;
                (l.n, "", false)
            }
        })
        .collect();
    joined_commands(pieces)
}

/// `owner/repo[/path]@<40 hex>` with `owner/repo` in [`ACTIONS`].
fn allowed_action(v: &str) -> bool {
    let Some((name, sha)) = unquote(v).split_once('@') else {
        return false;
    };
    let repo: Vec<&str> = name.splitn(3, '/').take(2).collect();
    sha.len() == 40
        && sha
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        && repo.len() == 2
        && ACTIONS.contains(&repo.join("/").as_str())
}

/// The inert-release rule on `release-bundle.yml`'s text: one message per breach, empty when it holds.
pub(crate) fn release_workflow_inert(text: &str) -> Vec<String> {
    let mut errors = Vec::new();
    let mut err = |n: usize, m: String| {
        errors.push(if n == 0 {
            format!("release-bundle.yml: {m}")
        } else {
            format!("release-bundle.yml:{n}: {m}")
        });
    };
    for (n, chars) in hidden_breaks(text) {
        err(
            n,
            format!(
                "{chars}: a line break or control character a line-based reader does not see; the subset has none"
            ),
        );
    }
    // A command over several lines (`run: >` folds its lines into one; a backslash continues a line) is read whole too.
    for (n, _, command) in multi_line_commands(&yaml_lines(text)) {
        for p in publishing(&command) {
            err(
                n,
                format!(
                    "`{p}` (a command over several lines) publishes, tags or signs; the workflow is inert"
                ),
            );
        }
    }
    for (start, end, e) in expressions(&text.to_ascii_lowercase()) {
        if start == end {
            continue; // the per-line pass reads it, with the token line's exception
        }
        let squeezed: String = e.chars().filter(|c| !c.is_whitespace()).collect();
        if whole_github(&e.replace(char::is_whitespace, " ")) {
            err(
                start,
                "the `github` context used whole; an expression reads named fields only".to_owned(),
            );
        }
        if squeezed.contains("github.token") || squeezed.contains("github[") {
            err(
                start,
                format!("the job token only as `{TOKEN_LINE}` (read-only by the permissions)"),
            );
        }
    }
    // Keys are compared lower-cased, so `Runs-On:` is read as `runs-on:`.
    let mut stack: Vec<(usize, String)> = Vec::new();
    let mut triggers: Vec<(usize, String)> = Vec::new();
    let mut top_permissions: Option<&str> = None;
    // Per job (a key one level under `jobs`): its `runs-on: ${{ matrix.runner }}` lines and its matrix `runner:`
    // lines.
    let mut jobs: Vec<(Vec<usize>, usize)> = Vec::new();
    for l in yaml_lines(text) {
        let lower = l.raw.to_ascii_lowercase();
        let key_lc = l.key.map(str::to_ascii_lowercase);
        for p in publishing(l.raw) {
            err(
                l.n,
                format!("`{p}` publishes, tags or signs; the workflow is inert"),
            );
        }
        let token_line = lower.trim() == TOKEN_LINE;
        if lower.contains("secrets") {
            err(l.n, "a release workflow reads no secret".to_owned());
        }
        if l.raw.contains('\t') {
            err(
                l.n,
                "a tab; the subset the rule reads has none (indent and separate with blanks)"
                    .to_owned(),
            );
        }
        if !token_line && whole_github_context(&lower, key_lc.as_deref() == Some("if")) {
            err(
                l.n,
                "the `github` context used whole; an expression reads named fields only".to_owned(),
            );
        }
        // Whitespace removed, as for the multi-line expressions: `${{ github . token }}` is the token too.
        let squeezed: String = lower.chars().filter(|c| !c.is_whitespace()).collect();
        if !token_line && (squeezed.contains("github.token") || squeezed.contains("github[")) {
            err(
                l.n,
                format!("the job token only as `{TOKEN_LINE}` (read-only by the permissions)"),
            );
        }
        if l.scalar {
            continue;
        }
        while stack.last().is_some_and(|(i, _)| *i >= l.indent) {
            stack.pop();
        }
        let parent = stack.last().map(|(_, k)| k.as_str());
        let top_on = key_lc.as_deref() == Some("on") && stack.is_empty();
        if let Some(form) = unmodelled(&l, top_on) {
            err(
                l.n,
                format!("{form}; the rule reads block YAML only, so this form is refused"),
            );
        }
        let Some(key) = key_lc.as_deref() else {
            continue;
        };
        let value = unquote(l.value);
        if stack.len() == 1 && parent == Some("jobs") {
            jobs.push((Vec::new(), 0));
        }
        let in_matrix = stack.iter().any(|(_, k)| k == "matrix");
        match (key, parent, stack.len()) {
            ("on", None, 0) => {
                let inline = value.trim_start_matches('[').trim_end_matches(']');
                triggers.extend(
                    inline
                        .split(',')
                        .map(str::trim)
                        .filter(|t| !t.is_empty())
                        .map(|t| (l.n, t.to_owned())),
                );
            }
            (t, Some("on"), 1) => triggers.push((l.n, t.to_owned())),
            ("permissions", p, depth) => {
                if depth == 0 && p.is_none() {
                    top_permissions = Some(value);
                }
                if !value.is_empty() && value != "{}" && value != "read-all" {
                    err(
                        l.n,
                        format!(
                            "permissions `{value}`; only `{{}}`, `read-all` or a block of read/none"
                        ),
                    );
                }
            }
            (scope, Some("permissions"), _) => {
                if value != "read" && value != "none" {
                    err(
                        l.n,
                        format!(
                            "permission `{scope}: {value}`; an inert release asks only read or none"
                        ),
                    );
                }
            }
            ("runs-on", ..) if value == MATRIX_RUNNER => match jobs.last_mut() {
                Some((lines, _)) => lines.push(l.n),
                None => err(
                    l.n,
                    format!("`runs-on: {MATRIX_RUNNER}` outside a job under `jobs:`"),
                ),
            },
            ("runs-on", ..) => {
                if !RELEASE_RUNNERS.contains(&value) && value != MATRIX_RUNNER {
                    err(
                        l.n,
                        format!(
                            "runs-on `{value}`; a release runs on the release runner only ({})",
                            RELEASE_RUNNERS.join(", ")
                        ),
                    );
                }
            }
            ("strategy" | "matrix" | "include", ..) if !value.is_empty() => {
                err(
                    l.n,
                    format!(
                        "`{key}: {value}`; a matrix is written out as a block, so the rule can read its runners"
                    ),
                );
            }
            ("if", ..) if value.starts_with('|') || value.starts_with('>') => {
                err(
                    l.n,
                    "an `if:` block scalar; write the condition on its own line".to_owned(),
                );
            }
            ("runner", ..) => {
                if in_matrix && let Some((_, runners)) = jobs.last_mut() {
                    *runners += 1;
                }
                if !RELEASE_RUNNERS.contains(&value) {
                    err(
                        l.n,
                        format!(
                            "matrix runner `{value}` is not the release runner ({})",
                            RELEASE_RUNNERS.join(", ")
                        ),
                    );
                }
            }
            ("uses", ..) if !allowed_action(value) => {
                err(
                    l.n,
                    format!(
                        "uses `{value}`; only {} pinned by a full commit SHA",
                        ACTIONS.join(", ")
                    ),
                );
            }
            _ => {}
        }
        stack.push((l.indent, key.to_owned()));
    }
    for (lines, runners) in jobs {
        if runners == 0 {
            for n in lines {
                err(
                    n,
                    format!(
                        "`runs-on: {MATRIX_RUNNER}` with no `runner:` line in its job's matrix"
                    ),
                );
            }
        }
    }
    if top_permissions != Some("{}") {
        err(
            0,
            "the workflow needs a top-level `permissions: {}`".to_owned(),
        );
    }
    if triggers.is_empty() {
        err(
            0,
            "no `on:` triggers found (a top-level `on:` with its triggers one level in)".to_owned(),
        );
    }
    for (n, t) in &triggers {
        if t != "workflow_dispatch" {
            err(
                *n,
                format!("trigger `{t}`; a release starts by hand only (workflow_dispatch)"),
            );
        }
    }
    errors
}

/// The second layer on the bundle script that `release-bundle.yml` runs: no publishing command on a line that is not a
/// comment.
pub(crate) fn bundle_script_inert(text: &str) -> Vec<String> {
    let mut errors = Vec::new();
    let code = text
        .lines()
        .enumerate()
        .filter(|(_, l)| !l.trim_start().starts_with('#'))
        .map(|(i, l)| (i + 1, l, false));
    for (n, _, command) in joined_commands(code) {
        for p in publishing(&command) {
            errors.push(format!(
                "release-bundle.sh:{n}: `{p}` (a command over several lines) publishes, tags or signs; the bundle is a dry run"
            ));
        }
    }
    for (i, line) in text.lines().enumerate() {
        if line.trim_start().starts_with('#') {
            continue;
        }
        for p in publishing(line) {
            errors.push(format!(
                "release-bundle.sh:{}: `{p}` publishes, tags or signs; the bundle is a dry run",
                i + 1
            ));
        }
    }
    errors
}

#[cfg(test)]
#[path = "release_workflow_tests.rs"]
mod tests;
