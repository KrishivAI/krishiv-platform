// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The secret matcher (T4): does a tool argument or a project parameter look like a secret? The MCP role refuses a
//! match with `KRISHIV_MCP_SECRET_IN_ARGUMENT` before anything runs, a project plan as a problem of the parameter;
//! neither logs or echoes the value.
//!
//! Tuned for what an agent pastes by mistake, never bare words: a connection string with credentials (a URL
//! with a password, or keyword pairs with a password key), a provider key prefix, a JWT, a PEM private key.
//! `WHERE password = 'x'` is a query, not a secret. `inputs_redacted` uses the same matcher. The platform's
//! own token prefixes join the key prefix list when ID1-3 fixes them.
//!
//! Spark's option lists (`OPTIONS (...)`, `TBLPROPERTIES (...)`, `DBPROPERTIES`, `SERDEPROPERTIES`) are read by a
//! rule of their own: one entry with a credential key is enough, in every spelling Spark takes (`password 'p'`,
//! `'password' = 'p'`, `password='p'`), because the keyword before the bracket tells it from a predicate.

/// What kind of secret an argument looks like. Never carries the matched text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretKind {
    /// A URL whose user info holds a password (`postgres://user:pass@host`).
    UrlPassword,
    /// Keyword pairs of a connection string with a password or key keyword (`host=h password=p`, `Pwd=p;`).
    ConnectionString,
    /// A known provider key or token prefix (`sk-ant-`, `AKIA…`, `ghp_`, …).
    ProviderKey,
    /// A JSON Web Token (three base64url parts, the first two JSON objects).
    Jwt,
    /// A PEM private key block.
    PemPrivateKey,
}

/// Prefixes of provider keys and tokens, each with the least number of key characters that must follow it.
/// Key characters are ASCII letters, digits, `_` and `-`.
const KEY_PREFIXES: &[(&str, usize)] = &[
    ("sk-ant-", 20),
    ("sk-proj-", 20),
    ("sk-", 32),
    ("ghp_", 30),
    ("gho_", 30),
    ("ghu_", 30),
    ("ghs_", 30),
    ("ghr_", 30),
    ("github_pat_", 30),
    ("glpat-", 20),
    ("xoxb-", 20),
    ("xoxp-", 20),
    ("xoxa-", 20),
    ("AIza", 35),
    ("hf_", 30),
    ("sk_live_", 20),
    ("rk_live_", 20),
];

/// Keywords whose value in a connection string is a credential (compared ignoring case).
const SECRET_KEYWORDS: &[&str] = &[
    "password",
    "pwd",
    "passwd",
    "accountkey",
    "sharedaccesskey",
    "sharedaccesssignature",
    "secret",
    "secret_access_key",
    "aws_secret_access_key",
    "client_secret",
    "sslpassword",
];

/// What a refusal names when an argument's name, not its value, looks like a secret.
pub const SECRET_NAME_PLACEHOLDER: &str = "(an argument name)";

/// Parts of a parameter name that say its value is a credential (compared ignoring case).
const SECRET_NAME_PARTS: &[&str] = &[
    "password",
    "passwd",
    "pwd",
    "secret",
    "token",
    "apikey",
    "credential",
    "credentials",
];

/// Two parts in a row that say the same (`api_key`, `access-key`, `private.key`).
const SECRET_NAME_PAIRS: &[(&str, &str)] = &[
    ("api", "key"),
    ("access", "key"),
    ("account", "key"),
    ("private", "key"),
    ("secret", "key"),
    ("client", "secret"),
];

/// Whether a name, such as a parameter's, says that its value is a credential: `password`, `db_password`,
/// `apiKey`, `client-secret`, or one of the connection string keywords. Parts are split at `_`, `-`, `.` and a
/// lower case letter followed by an upper case one. `pass` alone, `key` alone and `max_tokens` are no match; any
/// part that names a credential is one, `password_policy` too: a false match costs a renamed parameter.
#[must_use]
pub fn is_secret_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if SECRET_KEYWORDS.contains(&lower.as_str()) {
        return true;
    }
    let mut parts: Vec<String> = Vec::new();
    let mut part = String::new();
    let mut previous_lower = false;
    for c in name.chars() {
        if matches!(c, '_' | '-' | '.') {
            parts.push(std::mem::take(&mut part));
            previous_lower = false;
            continue;
        }
        if c.is_ascii_uppercase() && previous_lower {
            parts.push(std::mem::take(&mut part));
        }
        previous_lower = c.is_ascii_lowercase() || c.is_ascii_digit();
        part.push(c.to_ascii_lowercase());
    }
    parts.push(part);
    parts.retain(|p| !p.is_empty());
    parts
        .iter()
        .any(|p| SECRET_NAME_PARTS.contains(&p.as_str()))
        || parts
            .windows(2)
            .any(|w| SECRET_NAME_PAIRS.contains(&(w[0].as_str(), w[1].as_str())))
}

/// The first kind of secret found in `text`, if any.
#[must_use]
pub fn find_secret(text: &str) -> Option<SecretKind> {
    scan(text, &Reads::default())
}

/// [`find_secret`], adding the bytes it reads to `r`.
fn scan(text: &str, r: &Reads) -> Option<SecretKind> {
    if has_pem_private_key(r, text) {
        return Some(SecretKind::PemPrivateKey);
    }
    if has_url_password(r, text) {
        return Some(SecretKind::UrlPassword);
    }
    if has_connection_string(r, text) || has_option_list_secret(r, text) {
        return Some(SecretKind::ConnectionString);
    }
    if key_words(r, text).any(|word| is_provider_key(r, word)) {
        return Some(SecretKind::ProviderKey);
    }
    if has_jwt(r, text) {
        return Some(SecretKind::Jwt);
    }
    None
}

/// The name of the first argument (names and string values searched depth first, objects in key order) that looks like a secret.
/// Argument names are searched too. The name is the argument's top-level key; the value is never returned.
#[must_use]
pub fn find_secret_argument(
    args: &serde_json::Map<String, serde_json::Value>,
) -> Option<(String, SecretKind)> {
    args.iter().find_map(|(name, value)| {
        // A name that is itself the secret is never echoed: the refusal names it by a placeholder.
        if let Some(kind) = find_secret(name) {
            return Some((SECRET_NAME_PLACEHOLDER.to_owned(), kind));
        }
        value_secret(value).map(|kind| (name.clone(), kind))
    })
}

fn value_secret(value: &serde_json::Value) -> Option<SecretKind> {
    match value {
        serde_json::Value::String(text) => find_secret(text),
        serde_json::Value::Array(items) => items.iter().find_map(value_secret),
        serde_json::Value::Object(map) => map
            .iter()
            .find_map(|(key, inner)| find_secret(key).or_else(|| value_secret(inner))),
        _ => None,
    }
}

/// The bytes the scans read: each loop and each search adds the bytes it steps over or reads. The linearity test
/// bounds it by a constant times the input (`large_hostile_inputs_are_linear`: a deterministic bound, not a wall-clock ratio); a
/// work bound on an argument can read it later.
#[derive(Debug, Default)]
struct Reads(std::cell::Cell<usize>);

impl Reads {
    fn add(&self, bytes: usize) {
        self.0.set(self.0.get().saturating_add(bytes));
    }
}

fn is_key_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

/// Maximal runs of key characters.
fn key_words<'a>(r: &Reads, text: &'a str) -> impl Iterator<Item = &'a str> {
    r.add(text.len());
    text.split(|c: char| !is_key_char(c))
        .filter(|w| !w.is_empty())
}

fn is_provider_key(r: &Reads, word: &str) -> bool {
    r.add(word.len());
    if is_aws_access_key(word) {
        return true;
    }
    KEY_PREFIXES.iter().any(|(prefix, min)| {
        word.strip_prefix(prefix)
            .is_some_and(|rest| rest.len() >= *min && rest.chars().any(|c| c.is_ascii_digit()))
    })
}

/// `AKIA` or `ASIA` and 16 upper-case letters or digits, the whole word.
fn is_aws_access_key(word: &str) -> bool {
    (word.starts_with("AKIA") || word.starts_with("ASIA"))
        && word.len() == 20
        && word[4..]
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        && word[4..].chars().any(|c| c.is_ascii_digit())
}

fn has_pem_private_key(r: &Reads, text: &str) -> bool {
    r.add(text.len());
    text.match_indices("-----BEGIN ").any(|(at, _)| {
        let rest = &text[at + "-----BEGIN ".len()..];
        // The label ends at the next `-----`, which the next `-----BEGIN ` holds: each byte is read a bounded
        // number of times. `PRIVATE KEY` and PGP's `PRIVATE KEY BLOCK` both match.
        let end = rest.find("-----");
        r.add(end.map_or(rest.len(), |end| end * 2));
        end.is_some_and(|end| rest[..end].contains("PRIVATE KEY"))
    })
}

/// `scheme://user:password@host` or `scheme://:password@host` with a non-empty password.
fn has_url_password(r: &Reads, text: &str) -> bool {
    r.add(text.len());
    text.match_indices("://").any(|(at, _)| {
        let rest = &text[at + 3..];
        let end = rest
            .find(|c: char| {
                c.is_whitespace() || matches!(c, '/' | '?' | '#' | '\'' | '"' | '`' | ')' | ',')
            })
            .unwrap_or(rest.len());
        let authority = &rest[..end];
        r.add(end + authority.len() * 2);
        authority.rsplit_once('@').is_some_and(|(user_info, host)| {
            !host.is_empty()
                && user_info
                    .split_once(':')
                    .is_some_and(|(_, password)| !password.is_empty())
        })
    })
}

/// Dotted configuration keys whose value is a credential, matched as whole segments anywhere in the key
/// (`fs.s3a.secret.key`, `fs.azure.account.key.<account>.dfs.core.windows.net`). One such pair is enough.
const SECRET_KEY_SEGMENTS: &[&[&str]] = &[
    &["secret", "key"],
    &["account", "key"],
    &["session", "token"],
    &["private", "key"],
    &["sas", "token"],
    &["client", "secret"],
];

/// The key of a `key=value` part with a non-empty value (no space around `=`), as the connection-string
/// check reads it.
fn pair_key(part: &str) -> Option<&str> {
    let (key, value) = part.split_once('=')?;
    let key = key.trim_start_matches(['(', '\'', '"']);
    let value = value.trim_matches(['\'', '"', ')']);
    let key_ok = !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-');
    (key_ok && !value.is_empty()).then_some(key)
}

/// Whether a plain (undotted) key is a credential keyword.
fn is_secret_keyword(key: &str) -> bool {
    SECRET_KEYWORDS.iter().any(|k| key.eq_ignore_ascii_case(k))
}

/// Whether a dotted key names a credential: a segment run of [`SECRET_KEY_SEGMENTS`], or a Spark or Hadoop
/// key (`spark.`, `fs.`) whose last segment is a credential keyword. `u.password` (a qualified column) is not.
fn is_secret_dotted_key(key: &str) -> bool {
    let segments: Vec<String> = key.split('.').map(str::to_ascii_lowercase).collect();
    if segments.len() < 2 {
        return false;
    }
    let run = SECRET_KEY_SEGMENTS.iter().any(|marker| {
        segments
            .windows(marker.len())
            .any(|w| w.iter().zip(marker.iter()).all(|(a, b)| a == b))
    });
    let spark = matches!(segments[0].as_str(), "spark" | "fs")
        && segments.last().is_some_and(|last| is_secret_keyword(last));
    run || spark
}

/// A connection string with a credential, in its keyword forms:
/// - two **adjacent** `keyword=value` parts (no space around `=`; separated by `;`, `&`, `,` or white space,
///   nothing between them), one a credential keyword: libpq, ODBC, Azure strings. In SQL an `AND` stands between two
///   comparisons, so `tenant='a' AND secret='b'` is not one;
/// - a credential keyword right after `?` or `&` (a URL's query: `jdbc:mysql://db/x?user=u&password=p`);
/// - one dotted configuration key that names a credential (`SET fs.s3a.secret.key=…`).
fn has_connection_string(r: &Reads, text: &str) -> bool {
    // The previous non-empty part: `Some(is secret)` when it was a pair, `None` otherwise.
    let mut previous: Option<bool> = None;
    // The separator before the current part: the last `?` or `&` seen since the previous non-empty part, else
    // the separator that ended it.
    let mut before = ' ';
    let mut part_start = 0;
    for (at, c) in text.char_indices() {
        r.add(c.len_utf8());
        if matches!(c, ';' | '&' | '?' | ',') || c.is_whitespace() {
            let part = &text[part_start..at];
            if !part.is_empty() {
                if connection_part(r, part, before, &mut previous) {
                    return true;
                }
                before = c;
            } else if matches!(c, '?' | '&') {
                before = c;
            }
            part_start = at + c.len_utf8();
        }
    }
    let last = &text[part_start..];
    !last.is_empty() && connection_part(r, last, before, &mut previous)
}

/// One non-empty part of [`has_connection_string`]: whether it completes a match; updates `previous`.
fn connection_part(r: &Reads, part: &str, before: char, previous: &mut Option<bool>) -> bool {
    r.add(part.len());
    let Some(key) = pair_key(part) else {
        // A piece reached over a comma that is not a pair continues the value before it (`Password=hun,ter2`,
        // SQL Server's `Server=db,1433`): the pair before it still stands. Fable review of 1f10fb2, finding 1.
        if before != ',' {
            *previous = None;
        }
        return false;
    };
    if key.contains('.') {
        // A dotted pair right after a credential pair still completes the adjacent-pair rule
        // (`password=p;spark.app.name=x`); a lone dotted key is refused only when it names a credential.
        let found = is_secret_dotted_key(key) || *previous == Some(true);
        *previous = Some(false);
        return found;
    }
    let secret = is_secret_keyword(key);
    if secret && matches!(before, '?' | '&') {
        return true;
    }
    let found = previous.is_some_and(|previous_secret| previous_secret || secret);
    // A comma separates parts like `;` (`OPTIONS (user='app',password='hunter2')`), and a pair before it still
    // counts: a comma does not tell a projection (`SELECT id=1, password='p'`, refused, rare; the message sends it
    // to the console's SQL editor) from Spark's option list (`OPTIONS (user='app', password='hunter2')`, the form
    // a password takes in a statement). Fable review of 880b66f, finding 1.
    *previous = Some(secret);
    found
}

/// The words that open one of Spark's option lists, compared ignoring case.
const OPTION_LIST_WORDS: &[&str] = &[
    "options",
    "tblproperties",
    "dbproperties",
    "serdeproperties",
];

/// An option list with a credential: one of [`OPTION_LIST_WORDS`] as a whole word outside quotes and block
/// comments, optional white space or comments, `(`, then entries cut at top-level commas (quotes respected) up
/// to the closing bracket or the end of the text. An entry's key is its first token with quotes or back quotes
/// removed; one entry whose key names a credential, with a value, is a match.
///
/// Spark reads `\'` in a string as an escaped quote by default, and as a backslash and a quote under
/// `spark.sql.parser.escapedStringLiterals` or in `r'…'`; the text is read both ways and either reading is
/// enough. The word is searched once stepping over quoted runs (a string that holds `options (` opens no list)
/// and once reading into them (a statement pasted inside a string, `EXECUTE IMMEDIATE '… OPTIONS (password
/// ''p'')'` or `spark.sql("…")`). Inside a string or a command line, `--` and `/*` may be comments of the inner
/// statement or data (`s3a://b/*/x`, `/jobs/*/init.sql`, `databaseName=a--b`), and no one reading is right for
/// both: the reading into quotes is made twice, once stepping over comments and once over none. Six readings;
/// each is one pass: the search resumes after the list it read, so each byte is read a bounded number of times.
fn has_option_list_secret(r: &Reads, text: &str) -> bool {
    r.add(text.len());
    let lower = text.to_ascii_lowercase();
    [
        (true, true, true),
        (false, true, true),
        (true, false, true),
        (false, false, true),
        (true, false, false),
        (false, false, false),
    ]
    .into_iter()
    .any(|(escapes, skip_quotes, comments)| {
        option_lists_have_secret(
            r,
            text,
            &lower,
            Reading {
                escapes,
                skip_quotes,
                comments,
            },
        )
    })
}

/// One reading of [`has_option_list_secret`].
#[derive(Debug, Clone, Copy)]
struct Reading {
    /// A backslash in a string escapes the next character.
    escapes: bool,
    /// The word search steps over quoted runs.
    skip_quotes: bool,
    /// `--` and `/* … */` are comments, stepped over in the word search, before the `(` and in the list.
    comments: bool,
}

fn option_lists_have_secret(r: &Reads, text: &str, lower: &str, reading: Reading) -> bool {
    let mut from = 0;
    while from < lower.len() {
        let Some((word_end, open)) = next_option_list(r, lower, from, reading) else {
            return false;
        };
        let (entries, end) = list_entries(r, &text[open + 1..], reading.escapes, reading.comments);
        if entries.iter().any(|entry| option_entry_is_secret(r, entry)) {
            return true;
        }
        from = (open + 1 + end).max(word_end);
    }
    false
}

/// The index just past a quoted run that opens at `at` (`bytes[at]` is the quote), or the end of the text when
/// it is not closed.
fn skip_quoted(r: &Reads, bytes: &[u8], at: usize, escapes: bool) -> usize {
    let quote = bytes[at];
    let mut i = at + 1;
    while i < bytes.len() {
        r.add(1);
        if escapes && bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == quote {
            return i + 1;
        }
        i += 1;
    }
    bytes.len()
}

/// The index just past a `/* … */` comment that opens at `at`, or the end of the text when it is not closed.
fn skip_block_comment(r: &Reads, lower: &str, at: usize) -> usize {
    let close = lower[at + 2..].find("*/");
    r.add(close.map_or(lower.len() - at, |close| close + 4));
    close.map_or(lower.len(), |close| at + 2 + close + 2)
}

/// The index just past a `--` comment that opens at `at`: a line break (`\n` or a lone `\r`) ends it, as
/// Spark's `SIMPLE_COMMENT` does.
fn skip_line_comment(r: &Reads, text: &str, at: usize) -> usize {
    let end = text[at..].find(['\n', '\r']);
    r.add(end.map_or(text.len() - at, |end| end + 1));
    end.map_or(text.len(), |end| at + end + 1)
}

/// The first index at or after `at` that is neither white space nor inside a block or `--` comment.
fn skip_space_and_comments(r: &Reads, text: &str, at: usize) -> usize {
    skip_space(r, text, at, true)
}

/// The first index at or after `at` that is not white space nor, with `comments`, inside a block or `--`
/// comment.
fn skip_space(r: &Reads, text: &str, mut at: usize, comments: bool) -> usize {
    let bytes = text.as_bytes();
    loop {
        while at < bytes.len() && bytes[at].is_ascii_whitespace() {
            r.add(1);
            at += 1;
        }
        if comments && text[at..].starts_with("/*") {
            at = skip_block_comment(r, text, at);
        } else if comments && text[at..].starts_with("--") {
            at = skip_line_comment(r, text, at);
        } else {
            return at;
        }
    }
}

/// The next option-list word at or after `from`, outside comments (and outside quotes when `skip_quotes`), that
/// is followed by `(`: (the word's end, the bracket's index). One pass from `from`: a quoted run or a comment is
/// stepped over whole, so a string that holds `options (` opens no list, and an apostrophe in a `--` comment
/// opens no quoted run. The reading into quotes (`skip_quotes` false) is for a statement inside a string or a
/// command line, where `--` and `/*` may be data; with `comments` false it steps over no comment, here nor
/// before the `(`. The word search and the look for `(` always agree on block comments (both step over them or
/// neither does), which keeps each reading linear.
fn next_option_list(
    r: &Reads,
    lower: &str,
    from: usize,
    reading: Reading,
) -> Option<(usize, usize)> {
    let Reading {
        escapes,
        skip_quotes,
        comments,
    } = reading;
    let bytes = lower.as_bytes();
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    // Start at a word boundary: a run that began before `from` is not a whole word here.
    let mut at = from;
    while at > 0 && at < bytes.len() && is_ident(bytes[at - 1]) && is_ident(bytes[at]) {
        r.add(1);
        at += 1;
    }
    while at < bytes.len() {
        match bytes[at] {
            b'\'' | b'"' | b'`' if skip_quotes => {
                at = skip_quoted(r, bytes, at, escapes);
                continue;
            }
            b'/' if comments && lower[at..].starts_with("/*") => {
                at = skip_block_comment(r, lower, at);
                continue;
            }
            b'-' if comments && lower[at..].starts_with("--") => {
                at = skip_line_comment(r, lower, at);
                continue;
            }
            b if !is_ident(b) => {
                r.add(1);
                at += 1;
                continue;
            }
            _ => {}
        }
        let start = at;
        while at < bytes.len() && is_ident(bytes[at]) {
            r.add(1);
            at += 1;
        }
        if OPTION_LIST_WORDS.contains(&&lower[start..at]) {
            let open = skip_space(r, lower, at, comments);
            if bytes.get(open) == Some(&b'(') {
                return Some((at, open));
            }
        }
    }
    None
}

/// The entries of a list that starts right after its `(`: cut at commas outside quotes, comments and inner
/// brackets, up to the closing bracket (or the end). `escapes`: a backslash in a quote escapes the next
/// character; `comments`: comments are stepped over (not in the reading into quotes, where `--` and `/*` are
/// data: a path glob `s3a://b/*/x.csv`). Returns the entries and the index just past the list.
fn list_entries<'a>(
    r: &Reads,
    list: &'a str,
    escapes: bool,
    comments: bool,
) -> (Vec<&'a str>, usize) {
    let mut entries = Vec::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut depth = 0_usize;
    let mut start = 0;
    // The end of a comment being stepped over: the bytes before it are read as nothing.
    let mut comment_end = 0;
    for (at, c) in list.char_indices() {
        r.add(c.len_utf8());
        if at < comment_end {
            continue;
        }
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if escapes && c == '\\' {
                escaped = true;
            } else if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '\'' | '"' | '`' => quote = Some(c),
            '-' if comments && list[at..].starts_with("--") => {
                comment_end = skip_line_comment(r, list, at);
            }
            '/' if comments && list[at..].starts_with("/*") => {
                comment_end = skip_block_comment(r, list, at);
            }
            '(' => depth += 1,
            ')' if depth == 0 => {
                entries.push(&list[start..at]);
                return (entries, at + 1);
            }
            ')' => depth -= 1,
            ',' if depth == 0 => {
                entries.push(&list[start..at]);
                start = at + 1;
            }
            _ => {}
        }
    }
    entries.push(&list[start..]);
    (entries, list.len())
}

/// Whether one option-list entry (`password 'p'`, `'password' = 'p'`, `password='p'`) has a credential key and
/// a value. Without `=` the value must be a string literal (`'…'`, `"…"`, `r'…'`) or a number, as Spark's
/// option value is there: `CREATE TABLE options (id INT, password STRING)` is a column list. With `=` any
/// non-empty value is one. Comments before the key and between key and value are stepped over.
fn option_entry_is_secret(r: &Reads, entry: &str) -> bool {
    r.add(entry.len());
    let entry = entry[skip_space_and_comments(r, entry, 0)..].trim_end();
    let (key, rest) = match entry.chars().next() {
        Some(q @ ('\'' | '"' | '`')) => {
            let inner = &entry[1..];
            match inner.find(q) {
                Some(close) => (&inner[..close], &inner[close + 1..]),
                None => return false,
            }
        }
        Some(_) => {
            let end = entry
                .find(|c: char| c.is_whitespace() || c == '=')
                .unwrap_or(entry.len());
            (&entry[..end], &entry[end..])
        }
        None => return false,
    };
    let rest = &rest[skip_space_and_comments(r, rest, 0)..];
    let value = match rest.strip_prefix('=') {
        Some(value) => value.trim(),
        None => {
            let literal = rest
                .strip_prefix(['r', 'R'])
                .filter(|v| v.starts_with(['\'', '"']))
                .unwrap_or(rest);
            if !literal.starts_with(|c: char| c == '\'' || c == '"' || c.is_ascii_digit()) {
                return false;
            }
            literal
        }
    };
    let value = value.trim_matches(['\'', '"', '`']);
    !value.is_empty() && is_option_credential_key(key)
}

/// Whether an option-list key names a credential: a credential keyword, a credential dotted key, or any dotted
/// key whose last segment is a credential keyword (`kafka.ssl.key.password`): an option list holds no qualified
/// columns, so the `spark.` / `fs.` limit of [`is_secret_dotted_key`] is not needed here.
fn is_option_credential_key(key: &str) -> bool {
    is_secret_keyword(key)
        || is_secret_dotted_key(key)
        || key
            .rsplit_once('.')
            .is_some_and(|(_, last)| is_secret_keyword(last))
}

fn is_b64url(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c == b'-'
}

/// `eyJ…`.`eyJ…`.`…`: three maximal base64url runs joined by single dots, the first two starting as a JSON
/// object, each at least 8 long. One pass over the bytes: each is read a bounded number of times.
fn has_jwt(r: &Reads, text: &str) -> bool {
    let bytes = text.as_bytes();
    // The last two runs seen, each with whether a single `.` followed it directly.
    let mut runs: [(usize, usize); 3] = [(0, 0); 3];
    let mut count = 0_usize; // consecutive dot-joined runs so far
    let mut i = 0;
    while i < bytes.len() {
        if !is_b64url(bytes[i]) {
            r.add(1);
            count = 0;
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && is_b64url(bytes[i]) {
            r.add(1);
            i += 1;
        }
        let run = (start, i);
        if count >= 3 {
            runs = [runs[1], runs[2], run];
        } else {
            runs[count] = run;
            count += 1;
        }
        if count == 3 {
            let [h, p, s] = runs;
            let ok = |(a, b): (usize, usize), json: bool| {
                b - a >= 8 && (!json || bytes[a..].starts_with(b"eyJ"))
            };
            if ok(h, true) && ok(p, true) && ok(s, false) {
                return true;
            }
        }
        // A single dot followed by another run continues the chain; anything else ends it.
        if i + 1 < bytes.len() && bytes[i] == b'.' && is_b64url(bytes[i + 1]) {
            i += 1;
        } else {
            count = 0;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_that_say_credential() {
        for name in [
            "password",
            "PWD",
            "db_password",
            "dbPassword",
            "apiKey",
            "api_key",
            "client-secret",
            "github.token",
            "AccountKey",
            "aws_secret_access_key",
            "sslpassword",
        ] {
            assert!(is_secret_name(name), "{name}");
        }
        for name in [
            "env",
            "pass",
            "key",
            "max_tokens",
            "region",
            "catalog",
            "keyspace",
            "API",
        ] {
            assert!(!is_secret_name(name), "{name}");
        }
    }

    #[test]
    fn finds_each_kind() {
        let cases = [
            (
                "SELECT * FROM read_pg('postgres://app:hunter2@db:5432/x')",
                SecretKind::UrlPassword,
            ),
            // Fable review of 0d64815, finding 1: a glob before the word, a real comment inside the list.
            (
                "EXECUTE IMMEDIATE 'CREATE TABLE t USING csv LOCATION ''s3a://b/*/x'' OPTIONS (password ''hunter2'')'",
                SecretKind::ConnectionString,
            ),
            (
                "spark-sql -f /jobs/*/init.sql -e \"CREATE TABLE t USING jdbc OPTIONS (password 'hunter2')\"",
                SecretKind::ConnectionString,
            ),
            (
                "ls /a/*/b; spark-sql -e \"CREATE TABLE t USING jdbc OPTIONS (password 'hunter2')\"; ls /c/*/d",
                SecretKind::ConnectionString,
            ),
            (
                "EXECUTE IMMEDIATE 'CREATE TABLE t USING jdbc OPTIONS (user ''app'', -- it is ours, really\n password ''hunter2'')'",
                SecretKind::ConnectionString,
            ),
            (
                "EXECUTE IMMEDIATE 'CREATE TABLE t USING jdbc OPTIONS (user ''app'' -- closes )\n , password ''hunter2'')'",
                SecretKind::ConnectionString,
            ),
            (
                "EXECUTE IMMEDIATE 'CREATE TABLE t USING jdbc OPTIONS (/* ) */ password ''hunter2'')'",
                SecretKind::ConnectionString,
            ),
            // Fable review of e927c7c: `--` comments (finding 1), a statement inside a string (finding 2),
            // a number value and a comment before the value (nits a, b).
            (
                "-- don't drop this\nCREATE TABLE t USING jdbc OPTIONS (password 'hunter2')",
                SecretKind::ConnectionString,
            ),
            (
                "-- it's the staging table\nCREATE TABLE t USING jdbc OPTIONS (url 'jdbc:postgresql://db/x', user 'app', password 'hunter2')",
                SecretKind::ConnectionString,
            ),
            (
                "CREATE TABLE t USING jdbc OPTIONS -- c\n (password 'hunter2')",
                SecretKind::ConnectionString,
            ),
            (
                "CREATE TABLE t USING jdbc OPTIONS (user 'app', -- it's ours\n password 'hunter2')",
                SecretKind::ConnectionString,
            ),
            (
                "EXECUTE IMMEDIATE 'CREATE TABLE t USING jdbc OPTIONS (password ''hunter2'')'",
                SecretKind::ConnectionString,
            ),
            (
                "EXECUTE IMMEDIATE \"CREATE TABLE t USING jdbc OPTIONS (user 'app', password 'hunter2')\"",
                SecretKind::ConnectionString,
            ),
            (
                "spark.sql(\"CREATE TABLE t USING jdbc OPTIONS (password 'hunter2')\")",
                SecretKind::ConnectionString,
            ),
            (
                "CREATE TABLE t USING jdbc OPTIONS (password 12345678)",
                SecretKind::ConnectionString,
            ),
            (
                "CREATE TABLE t USING jdbc OPTIONS (password /* c */ 'hunter2')",
                SecretKind::ConnectionString,
            ),
            ("user=app password=hunter2,", SecretKind::ConnectionString),
            (
                "CREATE TABLE t USING jdbc OPTIONS (user='app', password='hunter2')",
                SecretKind::ConnectionString,
            ),
            (
                "CREATE TABLE t USING jdbc OPTIONS (url='jdbc:postgresql://db/x', user='app', password='hunter2')",
                SecretKind::ConnectionString,
            ),
            ("user=app, password=hunter2", SecretKind::ConnectionString),
            ("user=app,password=hunter2", SecretKind::ConnectionString),
            (
                "CREATE TABLE t USING jdbc OPTIONS (user='app',password='hunter2')",
                SecretKind::ConnectionString,
            ),
            (
                "CREATE TABLE t USING jdbc OPTIONS (url='jdbc:postgresql://db/x',user='app',password='hunter2')",
                SecretKind::ConnectionString,
            ),
            (
                "Server=db,1433;User=app;Password=hunter2",
                SecretKind::ConnectionString,
            ),
            (
                "host=db user=app password=hunter2 dbname=x",
                SecretKind::ConnectionString,
            ),
            (
                "Server=tcp:x;Database=y;User Id=u;Pwd=hunter2;",
                SecretKind::ConnectionString,
            ),
            (
                "DefaultEndpointsProtocol=https;AccountName=a;AccountKey=abc123==;",
                SecretKind::ConnectionString,
            ),
            (
                "key sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789",
                SecretKind::ProviderKey,
            ),
            ("AKIAIOSFODNN7EXAMPLE", SecretKind::ProviderKey),
            (
                concat!("ghp_", "abcdefghijklmnopqrstuvwxyz0123456789"),
                SecretKind::ProviderKey,
            ),
            (
                // Built from parts so secret scanners do not read a token here (made-up, jwt.io shape).
                concat!(
                    "Bearer eyJhbGciOiJIUzI1NiJ9",
                    ".eyJzdWIiOiIxMjM0NTY3ODkwIn0",
                    ".dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U"
                ),
                SecretKind::Jwt,
            ),
            (
                // Built from parts so secret scanners do not read a key block here (the body is "abc").
                concat!(
                    "-----BEGIN OPENSSH ",
                    "PRIVATE KEY-----\nabc\n-----END OPENSSH ",
                    "PRIVATE KEY-----"
                ),
                SecretKind::PemPrivateKey,
            ),
            (
                concat!("-----BEGIN ", "PRIVATE KEY-----"),
                SecretKind::PemPrivateKey,
            ),
            (
                concat!("-----BEGIN PGP ", "PRIVATE KEY BLOCK-----"),
                SecretKind::PemPrivateKey,
            ),
            ("redis://:hunter2@cache:6379/0", SecretKind::UrlPassword),
            (
                "jdbc:mysql://db/x?user=root&password=toor",
                SecretKind::ConnectionString,
            ),
            ("https://h/x?password=toor", SecretKind::ConnectionString),
            ("SET fs.s3a.secret.key=abc123", SecretKind::ConnectionString),
            // A credential pair right before a dotted pair: the adjacent-pair rule still holds.
            (
                "password=hunter2;spark.app.name=x",
                SecretKind::ConnectionString,
            ),
            (
                "Password=hunter2 spark.app.name=x",
                SecretKind::ConnectionString,
            ),
            (
                "SET fs.azure.account.key.acct.dfs.core.windows.net=abc123==",
                SecretKind::ConnectionString,
            ),
            (
                "SET spark.hadoop.javax.jdo.option.password=x",
                SecretKind::ConnectionString,
            ),
            ("Pwd=hunter2; Server=tcp:x", SecretKind::ConnectionString),
            (
                concat!("sk_live_", "abcdefghijklmnopqrstuvwxyz0123"),
                SecretKind::ProviderKey,
            ),
            // Fable review of 1f10fb2, finding 1: a comma inside a value.
            ("Password=hun,ter2;User=app", SecretKind::ConnectionString),
            ("password=pa,ss host=db", SecretKind::ConnectionString),
            (
                "Server=db,1433;Password=hunter2",
                SecretKind::ConnectionString,
            ),
            // Finding 2: Spark's option-list spellings, and a lone credential entry.
            (
                "CREATE TABLE t USING jdbc OPTIONS(user='app',password='hunter2')",
                SecretKind::ConnectionString,
            ),
            (
                "CREATE TABLE t USING jdbc OPTIONS ('user'='app','password'='hunter2')",
                SecretKind::ConnectionString,
            ),
            (
                "CREATE TABLE t USING jdbc OPTIONS (user 'app', password 'hunter2')",
                SecretKind::ConnectionString,
            ),
            (
                "CREATE TABLE t USING jdbc OPTIONS (user = 'app', password = 'hunter2')",
                SecretKind::ConnectionString,
            ),
            (
                "CREATE TABLE t USING jdbc OPTIONS (password='hunter2')",
                SecretKind::ConnectionString,
            ),
            (
                "CREATE TABLE t (a INT) USING parquet OPTIONS (a '1', b '2', password 'password')",
                SecretKind::ConnectionString,
            ),
            (
                "ALTER TABLE t SET TBLPROPERTIES ('a' = '1', 'password' = 'password')",
                SecretKind::ConnectionString,
            ),
            (
                "CREATE TABLE t USING jdbc options (`fs.s3a.secret.key` \"abc\")",
                SecretKind::ConnectionString,
            ),
            // Nit a: a comma inside a quoted value is refused, on the safe side.
            (
                "SELECT * FROM t WHERE a='x,password=y'",
                SecretKind::ConnectionString,
            ),
            // Fable review of a7dc9d2: `--` and `/*` are data inside a string or a command line (finding 1);
            // a lone `\r` ends a `--` comment (finding 2).
            (
                r#"spark-sql --master yarn -e "CREATE TABLE t USING jdbc OPTIONS (password 'hunter2')""#,
                SecretKind::ConnectionString,
            ),
            (
                r#"krishiv sql --profile prod "CREATE TABLE t USING jdbc OPTIONS (user 'app', password 'hunter2')""#,
                SecretKind::ConnectionString,
            ),
            (
                r#"spark.sql("SELECT '--' AS sep; CREATE TABLE t USING jdbc OPTIONS (password 'hunter2')")"#,
                SecretKind::ConnectionString,
            ),
            (
                "EXECUTE IMMEDIATE 'CREATE TABLE t USING csv OPTIONS (path ''s3a://b/*/x.csv'', password ''hunter2'')'",
                SecretKind::ConnectionString,
            ),
            (
                "EXECUTE IMMEDIATE 'CREATE TABLE t USING jdbc OPTIONS (url ''jdbc:sqlserver://h;databaseName=a--b'', password ''hunter2'')'",
                SecretKind::ConnectionString,
            ),
            (
                "EXECUTE IMMEDIATE 'CREATE TABLE t USING jdbc OPTIONS (user ''app'', -- it''s ours\n password ''hunter2'')'",
                SecretKind::ConnectionString,
            ),
            (
                "-- staging\rCREATE TABLE t USING jdbc OPTIONS (password 'hunter2')",
                SecretKind::ConnectionString,
            ),
            (
                "CREATE TABLE t USING jdbc OPTIONS (user 'app', -- ours\r password 'hunter2')",
                SecretKind::ConnectionString,
            ),
            // Fable review of 39cffad: findings 2 to 4 and nit a.
            (
                r"CREATE TABLE t USING kafka OPTIONS ('kafka.ssl.key.password' 'hunter2')",
                SecretKind::ConnectionString,
            ),
            (
                r"CREATE TABLE t USING kafka OPTIONS ('kafka.ssl.keystore.password' = 'hunter2', subscribe 'a')",
                SecretKind::ConnectionString,
            ),
            (
                r"CREATE TABLE t USING jdbc OPTIONS (path 'a\'b', password 'hunter2')",
                SecretKind::ConnectionString,
            ),
            (
                r"CREATE TABLE t USING jdbc OPTIONS (path 'C:\dir\', password 'hunter2')",
                SecretKind::ConnectionString,
            ),
            (
                r"CREATE TABLE t USING jdbc OPTIONS (password r'hunter2')",
                SecretKind::ConnectionString,
            ),
            (
                r"CREATE TABLE t USING jdbc OPTIONS (a 'x') COMMENT 'options (' TBLPROPERTIES (password 'hunter2')",
                SecretKind::ConnectionString,
            ),
            (
                r"CREATE TABLE t USING jdbc OPTIONS /* c */ (password 'hunter2')",
                SecretKind::ConnectionString,
            ),
        ];
        for (text, kind) in cases {
            assert_eq!(find_secret(text), Some(kind), "{text}");
        }
    }

    #[test]
    fn bare_words_and_honest_queries_pass() {
        let honest = [
            "SELECT * FROM users WHERE password = 'x'",
            "SELECT password, pwd FROM t WHERE secret='y'",
            "SELECT count(*) FROM s3_logs WHERE url LIKE 'https://example.com/a?b=c'",
            "SELECT 'postgres://host:5432/db' AS dsn",
            "SELECT 'https://user@host/x'",
            "SELECT * FROM t WHERE key = 'sk-short'",
            "SELECT task_id FROM ask_runs WHERE name = 'AKIA'",
            "SELECT * FROM t WHERE a=1 AND b=2",
            "SELECT 'eyJ' || col FROM t",
            "-----BEGIN CERTIFICATE-----",
            "SELECT * FROM t WHERE col = 'gho_short'",
            "SELECT skeleton_id FROM sk_table",
            "SELECT * FROM t WHERE tenant='a' AND secret='b'",
            "SELECT * FROM t WHERE tenant='a' AND password='b' AND pwd='c'",
            "SELECT * FROM users u WHERE u.password='x'",
            "SELECT * FROM cat.db.users WHERE db.users.password='x'",
            "SELECT 'a?b=c&d=e'",
            "SELECT * FROM t WHERE a=1,b=2",
            "SELECT * FROM t WHERE name IN ('a','b') AND password='x'",
            "SELECT options FROM t WHERE password = 'x'",
            "CREATE TABLE t USING jdbc OPTIONS (user 'app', password '')",
            "CREATE TABLE t USING parquet OPTIONS (path '/x', mode 'p')",
            "SELECT my_options(password) FROM t WHERE password = 'x'",
            // Fable review of 39cffad, finding 1: a column list, not an option list.
            "CREATE TABLE options (id INT, password STRING)",
            "CREATE TABLE options (secret BINARY, id INT)",
            "SELECT 'options (password' AS a, password = 'x' FROM t",
            // Fable review of e927c7c, finding 2: a string that holds `options (` is still no list in the
            // reading that steps into quotes.
            "SELECT * FROM t WHERE note = 'see options (below)' AND password = 'x'",
            "CREATE TABLE options (password STRING COMMENT 'the password', id INT)",
            "CREATE TABLE options (password STRING DEFAULT 'x')",
            "-- don't\nCREATE TABLE options (id INT, password STRING)",
            // Honest lines of the Fable review of a7dc9d2.
            "CREATE TABLE options (id INT, password -- the user's password\n STRING)",
            "CREATE TABLE options (id INT, password /* 1 */ STRING)",
            "CREATE TABLE options (id INT, -- password 'x'\n name STRING)",
            "CREATE TABLE options (password DECIMAL(10,2), secret INT)",
            "SELECT * FROM t WHERE note LIKE '%OPTIONS (password%'",
        ];
        for text in honest {
            assert_eq!(find_secret(text), None, "{text}");
        }
    }

    #[test]
    fn argument_search_names_the_argument_only() {
        let args = serde_json::json!({
            "max_rows": 10,
            "sql": "SELECT * FROM read_pg('mysql://root:toor@h/db')",
        });
        let serde_json::Value::Object(args) = args else {
            unreachable!("a json object literal");
        };
        assert_eq!(
            find_secret_argument(&args),
            Some(("sql".to_owned(), SecretKind::UrlPassword))
        );
    }

    #[test]
    fn a_secret_name_is_found_and_not_echoed() {
        let key = concat!("ghp_", "abcdefghijklmnopqrstuvwxyz0123456789");
        let mut args = serde_json::Map::new();
        args.insert(key.to_owned(), serde_json::Value::Bool(true));
        assert_eq!(
            find_secret_argument(&args),
            Some((SECRET_NAME_PLACEHOLDER.to_owned(), SecretKind::ProviderKey))
        );
    }

    #[test]
    fn nested_values_are_searched() {
        let key = concat!("ghp_", "abcdefghijklmnopqrstuvwxyz0123456789");
        let args = serde_json::json!({"opts": {"list": ["x", key]}});
        let serde_json::Value::Object(args) = args else {
            unreachable!("a json object literal");
        };
        assert_eq!(
            find_secret_argument(&args),
            Some(("opts".to_owned(), SecretKind::ProviderKey))
        );
    }

    /// Finding 2 of the Fable review of bb3f3cd: every scan reads each byte a bounded number of times. The
    /// quadratic scan took 29 s for one 1 MiB argument in a release build. The scans count the bytes they read
    /// ([`Reads`]); a linear scan stays within a constant times the input, a quadratic one reads about the input
    /// times the number of units (thousands of times the input here). A count, not a timing: a busy runner cannot
    /// decide it. The option-list units are the Fable review of a7dc9d2's bound inputs:
    /// `options/* ` and `options -- ` cost one scan to the end of the text per word when a comment is not stepped
    /// over whole.
    #[test]
    fn large_hostile_inputs_are_linear() {
        const UNITS: [&str; 15] = [
            "eyJ ",
            "eyJ.",
            "eyJabcdefgh.",
            "://",
            "-----BEGIN ",
            "a=b;",
            "a=b ",
            "?password=x&",
            "options -- ",
            "options/* ",
            "options (a -- ",
            "options (/* ",
            "-- options (\n",
            "options (password -- ",
            "\"options ('a--",
        ];
        /// Bytes read per input byte: the largest a linear scan needs is about 30.
        const BOUND: usize = 64;
        for unit in UNITS {
            let text = unit.repeat((64 << 10) / unit.len());
            let reads = Reads::default();
            let _ = scan(&text, &reads);
            let read = reads.0.get();
            assert!(
                read <= BOUND * text.len(),
                "{unit:?}: {read} bytes read for {} bytes of input",
                text.len()
            );
        }
    }
}
