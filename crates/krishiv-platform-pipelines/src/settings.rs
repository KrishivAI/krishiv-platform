// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The settings that a pipeline may give the engine, and where its SQL files give them.

/// The starts of the settings that the engine or its storage reads. Any other key is the author's own.
const ENGINE_SETTINGS: [&str; 4] = ["spark.", "krishiv.", "hive.", "fs."];

/// The engine's settings that change neither what a name means nor where files are, in lower case. Each is named: a new
/// one of the engine is refused until somebody has looked at it.
const HARMLESS_SETTINGS: [&str; 14] = [
    "krishiv.stream.recovery.closetimeout",
    "krishiv.stream.recovery.maxancestors",
    "krishiv.stream.recovery.maxfailedstarts",
    "krishiv.stream.recovery.oncorruptcheckpoint",
    "krishiv.stream.recovery.verifystate",
    "spark.sql.ansi.enabled",
    "spark.sql.autobroadcastjointhreshold",
    "spark.sql.files.maxpartitionbytes",
    "spark.sql.legacy.timeparserpolicy",
    "spark.sql.mapkeydeduppolicy",
    "spark.sql.session.timezone",
    "spark.sql.shuffle.partitions",
    "spark.sql.storeassignmentpolicy",
    "spark.sql.timestamptype",
];

/// The most bytes after the words `SET` that are read for one pipeline, over all its files. A comment or a key that
/// follows the word many times over is read again for each.
const MAX_READ: usize = 32 << 20;

/// The most characters of a key that a message repeats.
const MAX_SHOWN: usize = 128;

/// Whether a pipeline may set `key`: a setting of the engine only when it is known to be harmless. Some others change
/// what a name means (`spark.sql.defaultCatalog`, `spark.sql.caseSensitive`), where files are
/// (`spark.sql.warehouse.dir`, `spark.sql.streaming.checkpointLocation`) or how a text is read
/// (`spark.sql.variable.substitute`).
pub(crate) fn may_set(key: &str) -> bool {
    let lower = key.trim().to_ascii_lowercase();
    !ENGINE_SETTINGS.iter().any(|start| lower.starts_with(start))
        || HARMLESS_SETTINGS.contains(&lower.as_str())
        || lower.starts_with("spark.sql.adaptive.")
}

/// The start of `key` as a message may repeat it: what follows a stray quote can be any text of the file.
pub(crate) fn shown(key: &str) -> &str {
    let key = key.trim();
    let end = key
        .find(|c| !in_plain_key(c))
        .unwrap_or(key.len())
        .min(MAX_SHOWN);
    key.get(..end)
        .filter(|start| !start.is_empty())
        .unwrap_or("SET")
}

/// Whether `c` can be in a key without quotes.
fn in_plain_key(c: char) -> bool {
    c.is_ascii_alphanumeric() || "_.:".contains(c)
}

/// The first key after a word `SET` in `text` that a pipeline may not set, as [`shown`], with its line. `read` counts
/// the bytes read after such words: pass the same one for all files of a pipeline.
///
/// It looks at every such word, also in a comment or a text value: what counts as one of those is the engine's to say,
/// and a reading that differs from the engine's must not hide a setting. Files that take too long to read give `SET`.
pub(crate) fn refused_set<'a>(text: &'a str, read: &mut usize) -> Option<(usize, &'a str)> {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    text.char_indices().find_map(|(at, _)| {
        let (before, from) = text.split_at(at);
        // The engine reads a long s as an S too.
        let rest = from.strip_prefix(['s', 'S', '\u{17f}'])?;
        let (et, rest) = rest.split_at_checked(2)?;
        if before.ends_with(word) || !et.eq_ignore_ascii_case("et") || rest.starts_with(word) {
            return None;
        }
        let line = || before.matches('\n').count() + 1;
        let after = after_blanks(rest);
        let (key, key_bytes) = key_of(after);
        *read = read
            .saturating_add(rest.len().saturating_sub(after.len()))
            .saturating_add(key_bytes);
        if *read > MAX_READ {
            return Some((line(), "SET"));
        }
        let key = key?;
        (!may_set(key)).then(|| (line(), shown(key)))
    })
}

/// The key that `text` starts with, and how many bytes were read for it. A quoted key keeps its doubled backticks: no
/// setting of the engine has one in its name. A quote without an end gives no key: the engine refuses such a file.
fn key_of(text: &str) -> (Option<&str>, usize) {
    let Some(quoted) = text.strip_prefix('`') else {
        let end = text.find(|c| !in_plain_key(c)).unwrap_or(text.len());
        return (text.get(..end), end);
    };
    let mut from = 0;
    while let Some(at) = quoted.get(from..).and_then(|rest| rest.find('`')) {
        let end = from + at;
        if quoted
            .get(end + 1..)
            .is_some_and(|rest| rest.starts_with('`'))
        {
            from = end + 2;
        } else {
            return (quoted.get(..end), end);
        }
    }
    (None, quoted.len())
}

/// `text` after the blanks and comments it starts with, as Spark reads them: a backslash at the end of a `--` comment's
/// line takes the next line in, and `/* */` nests, but for a `/*+`.
fn after_blanks(mut text: &str) -> &str {
    loop {
        // No key starts with a character outside ASCII, so each of those counts as a blank.
        text = text.trim_start_matches(|c: char| !c.is_ascii_graphic());
        if let Some(comment) = text.strip_prefix("--") {
            let mut last = ' ';
            let end = comment.find(|c| {
                let ends = c == '\n' && last != '\\' || c == '\r';
                last = c;
                ends
            });
            text = end.and_then(|end| comment.get(end..)).unwrap_or_default();
        } else if let Some(comment) = text.strip_prefix("/*") {
            text = after_comment(comment);
        } else {
            return text;
        }
    }
}

/// `text` after the end of the `/*` comment it starts in, or nothing where the comment has no end.
fn after_comment(mut text: &str) -> &str {
    let mut depth = 1_usize;
    while depth > 0 {
        let Some(at) = text.find(['*', '/']) else {
            return "";
        };
        text = text.get(at..).unwrap_or_default();
        if let Some(rest) = text.strip_prefix("*/") {
            depth -= 1;
            text = rest;
        } else if let Some(rest) = text.strip_prefix("/*")
            && !rest.starts_with('+')
        {
            depth += 1;
            text = rest;
        } else {
            text = text.get(1..).unwrap_or_default();
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What is refused in a pipeline of one file.
    fn refused(text: &str) -> Option<(usize, &str)> {
        refused_set(text, &mut 0)
    }

    #[test]
    fn a_set_of_the_engine_is_found_however_it_is_written() {
        let key = "spark.sql.variable.substitute";
        for text in [
            "SET spark.sql.variable.substitute=true",
            "set\tspark.sql.variable.substitute = true;",
            "SET `spark.sql.variable.substitute` = true",
            "SET`spark.sql.variable.substitute`=true",
            "SELECT 1;SET spark.sql.variable.substitute=true",
            "/* a */SET/* b /* c */ = */spark.sql.variable.substitute=true",
            "SET -- a = b \\\n more\n -- c\n spark.sql.variable.substitute=true",
            "SET /* /*+ */ spark.sql.variable.substitute=true",
            "\u{17f}et spark.sql.variable.substitute=true",
            "SET\u{a0}\u{2003}spark.sql.variable.substitute=true",
            "SELECT '\\'; -- ';SET spark.sql.variable.substitute=true",
            "SET spark.sql.ansi.enabled=true; SET spark.sql.variable.substitute=true",
        ] {
            assert_eq!(refused(text).map(|found| found.1), Some(key), "{text}");
        }
        assert_eq!(
            refused("SELECT 1;\n\nSET krishiv.a=b").map(|f| f.0),
            Some(3)
        );
    }

    #[test]
    fn of_the_streaming_settings_only_the_named_ones_may_be_set() {
        for key in [
            "krishiv.stream.recovery.closeTimeout",
            "krishiv.stream.recovery.maxAncestors",
            "krishiv.stream.recovery.maxFailedStarts",
            "krishiv.stream.recovery.onCorruptCheckpoint",
            "krishiv.stream.recovery.verifyState",
        ] {
            assert!(may_set(key), "{key}");
            assert_eq!(refused(&format!("SET {key}=1")), None);
        }
        for key in [
            "krishiv.stream.recovery.another",
            "krishiv.stream.lateRows",
            "krishiv.stream.futureRows.action",
            "krishiv.stream.writerToken",
            "krishiv.pipeline.deploymentRetention",
            "krishiv.pipeline.historyRetention",
            "spark.sql.streaming.checkpointLocation",
        ] {
            assert!(!may_set(key), "{key}");
        }
    }

    #[test]
    fn a_file_that_takes_too_long_to_read_is_refused() {
        let text = "set/*".repeat(20_000);
        assert_eq!(refused(&text), Some((1, "SET")));
    }

    #[test]
    fn a_long_key_after_many_sets_is_not_read_for_each() {
        for key in ["a".repeat(100_000), format!("`{}`", "a".repeat(100_000))] {
            let text = format!("{}\n{key}", "-- set ".repeat(1_000));
            assert_eq!(refused(&text), Some((1, "SET")));
            assert_eq!(refused(&format!("SET {key}=1")), None);
        }
    }

    #[test]
    fn the_files_of_a_pipeline_share_one_limit() {
        let text = "set/*".repeat(3_000);
        assert_eq!(refused(&text), None);
        let mut read = 0;
        let found = (0..1_000).find_map(|_| refused_set(&text, &mut read));
        assert_eq!(found.map(|found| found.1), Some("SET"));
    }

    #[test]
    fn a_stray_quote_shows_nothing_of_the_file() {
        // Without an end it is no key: the engine refuses the file.
        let open = "-- set `spark.x\nSELECT 'secret'";
        assert_eq!(refused(open), None);
        for (text, key) in [
            ("-- set `spark.x\nSELECT 'secret';\nSELECT `a`", "spark.x"),
            ("-- set ` spark.x, secret`", "spark.x"),
            ("SET `spark.é`=1", "spark."),
        ] {
            assert_eq!(refused(text), Some((1, key)), "{text}");
        }
        assert_eq!(shown("'secret'"), "SET");
        assert_eq!(shown(&"a".repeat(500)).len(), MAX_SHOWN);
    }

    #[test]
    fn a_doubled_backtick_does_not_end_a_key() {
        let allowed = "spark.sql.ansi.enabled";
        assert_eq!(refused(&format!("SET `{allowed}`=true")), None);
        for text in [
            format!("SET `{allowed}``x`=true"),
            format!("SET `{allowed}```=true"),
        ] {
            assert_eq!(refused(&text), Some((1, allowed)), "{text}");
        }
        assert_eq!(refused("SET ``=1"), None);
        assert_eq!(refused("SET `a``spark.x`=1"), None);
    }

    #[test]
    fn other_texts_hold_no_refused() {
        for text in [
            "",
            "SET",
            "SET spark.sql.shuffle.partitions=8",
            "SET my.own=1",
            "SET TIME ZONE 'UTC'",
            "SELECT offset, asset spark FROM spark.a.b",
            "-- the whole set\nCREATE MATERIALIZED VIEW a AS SELECT * FROM spark.a",
            "SELECT a AS set FROM krishiv.a",
            "é set",
            "SET /* without an end spark.sql.caseSensitive=true",
        ] {
            assert_eq!(refused(text), None, "{text}");
        }
    }
}
