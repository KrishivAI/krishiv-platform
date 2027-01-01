// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `cargo xtask log-calls`: every log call of our crates has a fixed message and only listed fields. It reads
//! each file under `crates/*/src` as Rust tokens, so a call inside another macro is read too, and fails:
//!
//! - an event or span field whose name is not a field a call site may set in
//!   `krishiv_platform_types::log::LOG_FIELDS`;
//! - a message that is not one string literal, or holds `{` or `}`, or takes arguments;
//! - `target:`, which would make a line pass for another crate's;
//! - `#[instrument]` (also as `::tracing::instrument`, or under a `cfg_attr` that is not `test`-only), which records
//!   a function's arguments;
//! - a `use` or `extern crate` that renames `tracing` or one of its macros, whose calls this check would not see.
//!
//! Items marked `#[cfg(test)]` are not read (an item, or a match arm or field up to its comma).
//!
//! It reads names, not paths: a crate's own macro named `info!` is checked as a log call (fail closed).

use std::path::Path;

use krishiv_platform_types::log::{FieldSource, log_field};
use proc_macro2::{Delimiter, TokenStream, TokenTree};

use crate::files::tracked;

/// Which positions of a macro's arguments come before its fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Call {
    /// `info!(fields.., "message")`.
    Event,
    /// `event!(level, fields.., "message")`.
    LeveledEvent,
    /// `info_span!("name", fields..)`.
    Span,
    /// `span!(level, "name", fields..)`.
    LeveledSpan,
}

fn call_of(name: &str) -> Option<Call> {
    match name {
        "trace" | "debug" | "info" | "warn" | "error" => Some(Call::Event),
        "event" => Some(Call::LeveledEvent),
        "trace_span" | "debug_span" | "info_span" | "warn_span" | "error_span" => Some(Call::Span),
        "span" => Some(Call::LeveledSpan),
        _ => None,
    }
}

/// A finding: the line and what is wrong there.
type Finding = (usize, String);

/// The findings of one source file's text.
fn check_source(text: &str) -> Result<Vec<Finding>, String> {
    let tokens: TokenStream = text.parse().map_err(|e| format!("does not lex: {e}"))?;
    let mut findings = Vec::new();
    walk(&tokens.into_iter().collect::<Vec<_>>(), &mut findings);
    Ok(findings)
}

pub(crate) fn is_punct(token: Option<&TokenTree>, wanted: char) -> bool {
    matches!(token, Some(TokenTree::Punct(p)) if p.as_char() == wanted)
}

pub(crate) fn line_of(token: &TokenTree) -> usize {
    token.span().start().line
}

/// Reads the tree of a `use` or `extern crate` item: fails an `as` that renames `tracing`, or a log macro under it.
fn check_renames(tokens: &[TokenTree], mut under: bool, findings: &mut Vec<Finding>) {
    let from_outside = under;
    let mut last = String::new();
    for (at, token) in tokens.iter().enumerate() {
        match token {
            TokenTree::Punct(p) if p.as_char() == ';' => return,
            TokenTree::Punct(p) if p.as_char() == ',' => {
                under = from_outside;
                last.clear();
            }
            TokenTree::Group(group) => {
                let inner: Vec<TokenTree> = group.stream().into_iter().collect();
                check_renames(&inner, under, findings);
            }
            TokenTree::Ident(word) if word == "as" => {
                let silent = matches!(tokens.get(at + 1), Some(TokenTree::Ident(a)) if a == "_");
                // `instrument` too: `#[observe]` would record the arguments past the attribute check.
                let log_name = matches!(last.as_str(), "tracing" | "self" | "instrument")
                    || call_of(&last).is_some();
                if under && log_name && !silent {
                    findings.push((
                        line_of(token),
                        format!("`{last}` of `tracing` is not renamed: the log check knows the calls by name"),
                    ));
                }
            }
            TokenTree::Ident(word) => {
                last = word.to_string();
                under |= last == "tracing";
            }
            _ => {}
        }
    }
}

/// Reads a run of tokens, and every group inside it.
fn walk(tokens: &[TokenTree], findings: &mut Vec<Finding>) {
    let mut at = 0;
    while let Some(token) = tokens.get(at) {
        match token {
            TokenTree::Punct(p) if p.as_char() == '#' => {
                if let Some(TokenTree::Group(attribute)) = tokens.get(at + 1)
                    && attribute.delimiter() == Delimiter::Bracket
                {
                    let inner: String = attribute.stream().to_string().split_whitespace().collect();
                    if inner == "cfg(test)" {
                        at = past_item(tokens, at + 2);
                        continue;
                    }
                    if records_arguments(&attribute.stream().into_iter().collect::<Vec<_>>()) {
                        findings.push((
                            line_of(token),
                            "`#[instrument]` records the function's arguments; make the span with its fields"
                                .to_owned(),
                        ));
                    }
                    // A doc comment or another attribute holds no call.
                    at += 2;
                    continue;
                }
            }
            TokenTree::Ident(name) if is_punct(tokens.get(at + 1), '!') => {
                if let Some(call) = call_of(&name.to_string())
                    && let Some(TokenTree::Group(arguments)) = tokens.get(at + 2)
                {
                    let arguments: Vec<TokenTree> = arguments.stream().into_iter().collect();
                    check_call(call, line_of(token), &arguments, findings);
                }
            }
            TokenTree::Ident(word)
                // `use<..>` after `impl` names captured parameters and imports nothing.
                if (word == "use" && !is_punct(tokens.get(at + 1), '<'))
                    || (word == "crate"
                        && matches!(at.checked_sub(1).and_then(|i| tokens.get(i)),
                            Some(TokenTree::Ident(w)) if w == "extern")) =>
            {
                check_renames(&tokens[at + 1..], false, findings);
            }
            TokenTree::Group(group) => {
                walk(&group.stream().into_iter().collect::<Vec<_>>(), findings);
            }
            _ => {}
        }
        at += 1;
    }
}

/// Whether an attribute's tokens (inside `#[..]`) put `instrument` on the item: `instrument`, `tracing::instrument`
/// or `::tracing::instrument`, alone or under a `cfg_attr` whose predicate is not `test`.
fn records_arguments(attribute: &[TokenTree]) -> bool {
    if let [TokenTree::Ident(word), TokenTree::Group(inner)] = attribute
        && word == "cfg_attr"
        && inner.delimiter() == Delimiter::Parenthesis
    {
        let inner: Vec<TokenTree> = inner.stream().into_iter().collect();
        let mut parts = parts(&inner).into_iter();
        let test_only = parts
            .next()
            .is_some_and(|p| matches!(p, [TokenTree::Ident(w)] if w == "test"));
        return !test_only && parts.any(records_arguments);
    }
    let path: String = attribute
        .iter()
        .take_while(|t| !matches!(t, TokenTree::Group(_)))
        .map(ToString::to_string)
        .collect();
    matches!(
        path.as_str(),
        "instrument" | "tracing::instrument" | "::tracing::instrument"
    )
}

/// Whether the token at `at` is the `>` of `->` or `=>`, not a closing angle bracket.
fn is_arrow(tokens: &[TokenTree], at: usize) -> bool {
    matches!(at.checked_sub(1).and_then(|i| tokens.get(i)),
        Some(TokenTree::Punct(p)) if matches!(p.as_char(), '-' | '=') && p.spacing() == proc_macro2::Spacing::Joint)
}

/// The index after the item that starts at `at`: past its body in braces, its `;`, or the `,` that ends it (a
/// match arm, a field), a comma inside `<..>` excepted. A `<` cannot be told from a comparison here: the `=>` of a
/// match arm closes every open one (no type's angles span it), so a guard `if a < b` still ends at the arm's comma,
/// but a comparison in an arm's body without braces (`=> a < b,`) runs the skip on to the next `;` or brace, which
/// skips the next arm unread. An item with a comma before its body at depth 0 (`impl X where A: B, C: D { .. }`)
/// ends at that comma and its test-only body is read: a false finding at worst, never a missed one.
pub(crate) fn past_item(tokens: &[TokenTree], mut at: usize) -> usize {
    let mut angles = 0_usize;
    while let Some(token) = tokens.get(at) {
        at += 1;
        match token {
            TokenTree::Group(group) if group.delimiter() == Delimiter::Brace => break,
            TokenTree::Punct(p) if p.as_char() == ';' => break,
            TokenTree::Punct(p) if p.as_char() == ',' && angles == 0 => break,
            TokenTree::Punct(p) if p.as_char() == '<' => angles += 1,
            TokenTree::Punct(p) if p.as_char() == '>' && is_arrow(tokens, at - 1) => {
                if is_punct(tokens.get(at - 2), '=') {
                    angles = 0;
                }
            }
            TokenTree::Punct(p) if p.as_char() == '>' => {
                angles = angles.saturating_sub(1);
            }
            _ => {}
        }
    }
    at
}

/// The arguments, split at the commas between them; a comma inside a turbofish (`::<a, b>`) is not between two.
fn parts(arguments: &[TokenTree]) -> Vec<&[TokenTree]> {
    let mut found = Vec::new();
    let mut start = 0;
    let mut angles = 0_usize;
    for (at, token) in arguments.iter().enumerate() {
        let TokenTree::Punct(p) = token else {
            continue;
        };
        match p.as_char() {
            '<' if angles > 0
                || (at >= 2
                    && is_punct(arguments.get(at - 1), ':')
                    && is_punct(arguments.get(at - 2), ':')) =>
            {
                angles += 1;
            }
            '>' if angles > 0 && !is_arrow(arguments, at) => angles -= 1,
            ',' if angles == 0 => {
                found.push(&arguments[start..at]);
                start = at + 1;
            }
            _ => {}
        }
    }
    found.push(&arguments[start..]);
    found.into_iter().filter(|part| !part.is_empty()).collect()
}

/// Whether a message literal's source has a character escape (`\x7b`, `\u{7d}`): the text it stands for is not
/// the text the brace check reads, so such a message is not taken as fixed text.
fn has_char_escape(token: &TokenTree) -> bool {
    let text = token.to_string();
    if text.starts_with('r') {
        return false;
    }
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\\' && matches!(chars.next(), Some('x' | 'u')) {
            return true;
        }
    }
    false
}

/// The text of a token that is a string literal (plain or raw).
fn string_literal(token: &TokenTree) -> Option<String> {
    let TokenTree::Literal(literal) = token else {
        return None;
    };
    let text = literal.to_string();
    let quoted = text
        .strip_prefix('r')
        .map_or(text.as_str(), |raw| raw.trim_matches('#'));
    quoted
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .map(str::to_owned)
}

/// A field's name at the start of a part: `a.b = v`, `a`, `%a`, `?a`, `"a" = v`.
fn field_name(part: &[TokenTree]) -> Option<String> {
    let part = match part.first() {
        Some(TokenTree::Punct(p)) if p.as_char() == '%' || p.as_char() == '?' => &part[1..],
        _ => part,
    };
    if let Some(quoted) = part.first().and_then(string_literal) {
        return is_punct(part.get(1), '=').then_some(quoted);
    }
    let mut name = String::new();
    let mut at = 0;
    while let Some(TokenTree::Ident(ident)) = part.get(at) {
        name.push_str(&ident.to_string());
        at += 1;
        if !is_punct(part.get(at), '.') {
            break;
        }
        name.push('.');
        at += 1;
    }
    let ends = at == part.len() || is_punct(part.get(at), '=');
    (!name.is_empty() && ends).then_some(name)
}

fn check_field(line: usize, part: &[TokenTree], findings: &mut Vec<Finding>) {
    match field_name(part) {
        Some(name) if log_field(&name).is_some_and(|f| f.source != FieldSource::Line) => {}
        Some(name) => findings.push((
            line,
            format!(
                "`{name}` is not a field a log call may set: add it to \
                 `krishiv_platform_types::log::LOG_FIELDS`, or use a listed one"
            ),
        )),
        None => {
            let text: TokenStream = part.iter().cloned().collect();
            findings.push((line, format!("`{text}` is not a listed field")));
        }
    }
}

fn check_call(call: Call, line: usize, arguments: &[TokenTree], findings: &mut Vec<Finding>) {
    let mut level_due = matches!(call, Call::LeveledEvent | Call::LeveledSpan);
    let mut name_due = matches!(call, Call::Span | Call::LeveledSpan);
    let all = parts(arguments);
    for (index, part) in all.iter().enumerate() {
        let line = part.first().map_or(line, line_of);
        // `target: ..` and `parent: ..` are told from a path (`::`) by their one colon.
        if let [TokenTree::Ident(word), TokenTree::Punct(colon), rest @ ..] = part
            && colon.as_char() == ':'
            && !is_punct(rest.first(), ':')
        {
            if word == "target" {
                findings.push((line, "a log call does not set its `target`".to_owned()));
            }
            continue;
        }
        if level_due {
            level_due = false;
            continue;
        }
        if let [TokenTree::Group(braced)] = part
            && braced.delimiter() == Delimiter::Brace
        {
            let inner: Vec<TokenTree> = braced.stream().into_iter().collect();
            for field in parts(&inner) {
                check_field(line, field, findings);
            }
            continue;
        }
        let literal = part.first().and_then(string_literal);
        if name_due {
            name_due = false;
            if literal.is_none() || part.len() != 1 {
                findings.push((line, "a span's name is a string literal".to_owned()));
            }
            continue;
        }
        let is_message = matches!(call, Call::Event | Call::LeveledEvent)
            && literal.is_some()
            && !is_punct(part.get(1), '=');
        if is_message {
            let text = literal.unwrap_or_default();
            if part.len() != 1
                || index + 1 != all.len()
                || text.contains(['{', '}'])
                || part.first().is_some_and(has_char_escape)
            {
                findings.push((
                    line,
                    "a log message is fixed text: put a value in a listed field".to_owned(),
                ));
            }
            return;
        }
        check_field(line, part, findings);
    }
}

/// Whether the log check reads this tracked file.
fn is_read(path: &str) -> bool {
    path.starts_with("crates/")
        && path.contains("/src/")
        && Path::new(path).extension().is_some_and(|e| e == "rs")
}

/// `cargo xtask log-calls`.
pub(crate) fn log_calls(root: &Path) -> Result<(), Vec<String>> {
    let mut errors = Vec::new();
    for path in tracked(root)?.into_iter().filter(|p| is_read(p)) {
        let found = std::fs::read_to_string(root.join(&path))
            .map_err(|e| e.to_string())
            .and_then(|text| check_source(&text));
        match found {
            Ok(findings) => errors.extend(
                findings
                    .into_iter()
                    .map(|(line, what)| format!("{path}:{line}: {what}")),
            ),
            Err(e) => errors.push(format!("{path}: {e}")),
        }
    }
    if errors.is_empty() {
        println!("log-calls: ok");
        Ok(())
    } else {
        Err(errors)
    }
}

#[cfg(test)]
mod tests {
    use super::{check_source, is_read, log_calls};

    /// The lines and findings of a function body.
    fn found(body: &str) -> Vec<String> {
        check_source(&format!("fn f() {{\n{body}\n}}"))
            .unwrap_or_else(|e| unreachable!("{e}"))
            .into_iter()
            .map(|(line, what)| format!("{line}: {what}"))
            .collect()
    }

    #[test]
    fn listed_fields_and_a_fixed_message_pass() {
        for body in [
            r#"info!("a request failed");"#,
            r#"tracing::warn!(code = e.code(), org_id = %id, "refused",);"#,
            r#"error!(%code, ?class, trace_id, "refused");"#,
            r#"error!(parent: &span, code = f(a, b), "refused");"#,
            r#"debug!({ code = 1, class = "x" }, "raw");"#,
            r##"info!("code" = 1, r#"a "raw" message"#);"##,
            r#"event!(Level::INFO, code = 1, "x");"#,
            r#"event!(tracing::Level::INFO, "x");"#,
            r#"let s = info_span!("request", trace_id = %id, compute_id = Empty);"#,
            r#"let s = span!(Level::INFO, "request", org_id = 1);"#,
            r#"let s = info_span!(parent: None, "request");"#,
            r#"info!(code = 1);"#,
            r#"println!("{x}"); my_error!(password = 1);"#,
        ] {
            assert_eq!(found(body), Vec::<String>::new(), "{body}");
        }
    }

    #[test]
    fn an_unlisted_or_writer_field_fails() {
        for (body, name) in [
            (r#"info!(password = p, "x");"#, "password"),
            (r#"info!(%query, "x");"#, "query"),
            (r#"info!(db.statement = q, "x");"#, "db.statement"),
            (r#"info!("header" = h, "x");"#, "header"),
            (r#"info!(message = m);"#, "message"),
            (r#"info!(msg = m, "x");"#, "msg"),
            (r#"info!(ts = 1, "x");"#, "ts"),
            (r#"debug!({ sql = q }, "x");"#, "sql"),
            (r#"let s = info_span!("request", user = u);"#, "user"),
            (
                r#"let s = span!(Level::INFO, "request", email = u);"#,
                "email",
            ),
        ] {
            let got = found(body);
            assert_eq!(got.len(), 1, "{body}: {got:?}");
            assert!(
                got[0].starts_with(&format!("2: `{name}` is not")),
                "{got:?}"
            );
        }
        let got = found(r#"info!(self.id(), "x");"#);
        assert_eq!(got, ["2: `self . id ()` is not a listed field"]);
    }

    #[test]
    fn a_renamed_macro_or_crate_fails() {
        for body in [
            "use tracing::info as note;",
            "use ::tracing::error as oops;",
            "use tracing::{debug, warn as note};",
            "use {std::fmt, tracing::info as note};",
            "pub(crate) use tracing::info_span as scope;",
            "use tracing::event as say;",
            "use tracing::instrument as observe;",
            "use tracing::{info, instrument as observe};",
            "use tracing as t;",
            "use tracing::{self as t};",
            "extern crate tracing as t;",
        ] {
            let got = found(body);
            assert_eq!(got.len(), 1, "{body}: {got:?}");
            assert!(got[0].contains("is not renamed"), "{got:?}");
        }
        for body in [
            "use tracing::{info, Level as L, Instrument as _};",
            "use std::error as failure;",
            "use {tracing::info, std::error as failure};",
            "use std::fmt::Error as FmtError; let n = status as u16;",
            "fn f() -> impl Sized + use<'static> { tracing::info!(\"x\"); error as u8 }",
        ] {
            assert_eq!(found(body), Vec::<String>::new(), "{body}");
        }
    }

    #[test]
    fn a_formatted_message_fails() {
        for body in [
            r#"info!("user {name}");"#,
            r#"info!("user {}", name);"#,
            r#"info!("a brace {{");"#,
            r#"info!(code = 1, "user {}", name);"#,
            r#"event!(Level::INFO, "user {name}");"#,
        ] {
            let got = found(body);
            assert_eq!(
                got,
                ["2: a log message is fixed text: put a value in a listed field"],
                "{body}"
            );
        }
        assert_eq!(
            found(r#"info!(format!("user {name}"));"#).len(),
            1,
            "a message made at run time"
        );
        assert_eq!(
            found(r#"let s = info_span!(name);"#),
            ["2: a span's name is a string literal"]
        );
    }

    #[test]
    fn a_target_and_instrument_fail() {
        assert_eq!(
            found(r#"warn!(target: "sqlx::query", "x");"#),
            ["2: a log call does not set its `target`"]
        );
        for attribute in [
            "#[instrument]",
            "#[tracing::instrument(skip_all)]",
            "#[::tracing::instrument]",
            "#[cfg_attr(unix, tracing::instrument)]",
            "#[cfg_attr(feature = \"x\", instrument(skip_all))]",
            "#[cfg_attr(unix, cfg_attr(not(test), instrument))]",
        ] {
            let got = found(&format!("{attribute}\nfn g() {{}}"));
            assert_eq!(got.len(), 1, "{attribute}: {got:?}");
            assert!(got[0].starts_with("2: `#[instrument]`"), "{got:?}");
        }
    }

    #[test]
    fn a_test_only_instrument_or_another_attribute_passes() {
        for attribute in [
            "#[cfg_attr(test, instrument)]",
            "#[cfg_attr(unix, inline)]",
            "#[instrumented]",
            "#[my::instrument]",
        ] {
            let got = found(&format!("{attribute}\nfn g() {{}}"));
            assert_eq!(got, Vec::<String>::new(), "{attribute}");
        }
    }

    #[test]
    fn a_message_with_a_character_escape_fails() {
        for body in [
            r#"info!("\x7bcount\x7d");"#,
            r#"info!("\u{7b}count\u{7d}");"#,
        ] {
            assert_eq!(
                found(body),
                ["2: a log message is fixed text: put a value in a listed field"],
                "{body}"
            );
        }
        for body in [
            r#"info!("a \"quoted\" word\n");"#,
            r#"info!("a back\\slash x");"#,
            r#"info!(r"raw \x7b stays text");"#,
        ] {
            assert_eq!(found(body), Vec::<String>::new(), "{body}");
        }
    }

    #[test]
    fn a_turbofish_comma_splits_no_field() {
        assert_eq!(
            found(r#"tracing::info!(code = classify::<u8, u16>(), "classified");"#),
            Vec::<String>::new()
        );
        let got = found(r#"info!(code = a < b, sql = c > d, "x");"#);
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(got[0].starts_with("2: `sql` is not"), "{got:?}");
    }

    #[test]
    fn a_test_only_match_arm_skips_that_arm_only() {
        let got = found("match n {\n #[cfg(test)] 0 => (),\n _ => tracing::info!(detail = 1),\n}");
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(got[0].starts_with("4: `detail` is not"), "{got:?}");
        let source = "#[cfg(test)]\nfn t() -> Result<u8, u16> { info!(password = 1); Ok(1) }\n\
                      fn g() { info!(sql = 1); }";
        let got = check_source(source).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].0, 3);
        // A guard's comparison opens no angle past the arm's `=>`: the next arm is still read.
        let got = found(
            "match n {\n #[cfg(test)] 0 if a < b => (),\n _ => tracing::info!(detail = 1),\n}",
        );
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(got[0].starts_with("4: `detail` is not"), "{got:?}");
    }

    #[test]
    fn calls_inside_macros_and_blocks_are_read_and_tests_are_not() {
        let got = found("tokio::select! {\n _ = a => { if x { warn!(password = 1, \"x\") } }\n}");
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(got[0].starts_with("3: `password`"), "{got:?}");
        let source = "#[cfg(test)]\nmod tests { fn t() { info!(password = 1); } }\n\
                      #[cfg(test)]\nuse tracing::info;\n/// `info!(a = 1)`\nfn g() { info!(sql = 1); }";
        let got = check_source(source).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].0, 6);
    }

    #[test]
    fn reads_crate_sources_only_and_the_repository_passes() {
        assert!(is_read("crates/platformd/src/main.rs"));
        assert!(!is_read("crates/platformd/tests/it.rs"));
        assert!(!is_read("xtask/src/logging.rs"));
        assert!(check_source("fn f( {").is_err());
        let root = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/.."));
        assert_eq!(log_calls(root), Ok(()));
    }
}
