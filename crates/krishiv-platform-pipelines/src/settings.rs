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

/// The most bytes of comments and blanks after a word `SET` that are read for one file, over all its `SET`s. Comments
/// that hold the word many times over are read again for each.
const MAX_SKIPPED: usize = 32 << 20;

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

/// The first key after a word `SET` in `text` that a pipeline may not set, with its line.
///
/// It looks at every such word, also in a comment or a text value: what counts as one of those is the engine's to say,
/// and a reading that differs from the engine's must not hide a setting. A file that takes too long to read gives `SET`.
pub(crate) fn refused_set(text: &str) -> Option<(usize, &str)> {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let mut skipped = 0_usize;
    text.char_indices().find_map(|(at, _)| {
        let (before, from) = text.split_at(at);
        // The engine reads a long s as an S too.
        let rest = from.strip_prefix(['s', 'S', '\u{17f}'])?;
        let (et, rest) = rest.split_at_checked(2)?;
        if before.ends_with(word) || !et.eq_ignore_ascii_case("et") || rest.starts_with(word) {
            return None;
        }
        let line = || before.matches('\n').count() + 1;
        let given = rest.len();
        let rest = after_blanks(rest);
        skipped = skipped.saturating_add(given.saturating_sub(rest.len()));
        if skipped > MAX_SKIPPED {
            return Some((line(), "SET"));
        }
        let key = match rest.strip_prefix('`') {
            Some(quoted) => quoted.split('`').next(),
            None => rest
                .split(|c: char| !(c.is_ascii_alphanumeric() || "_.:".contains(c)))
                .next(),
        }?;
        (!may_set(key)).then(|| (line(), key))
    })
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
            assert_eq!(refused_set(text).map(|found| found.1), Some(key), "{text}");
        }
        assert_eq!(
            refused_set("SELECT 1;\n\nSET krishiv.a=b").map(|f| f.0),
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
            assert_eq!(refused_set(&format!("SET {key}=1")), None);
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
        assert_eq!(refused_set(&text), Some((1, "SET")));
    }

    #[test]
    fn other_texts_hold_no_refused_set() {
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
            assert_eq!(refused_set(text), None, "{text}");
        }
    }
}
