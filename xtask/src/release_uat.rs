// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The manual-test half of `release-check`: `release/uat.toml` holds the result of every journey of the release, and
//! a release (not a pre-release) needs a pass or a dated exception for each (audit finding F-41).

use std::collections::BTreeMap;

/// The file's path from the root.
pub(crate) const UAT_PATH: &str = "release/uat.toml";

/// The page whose `## J...` headings name the journeys added since 0.1.
pub(crate) const JOURNEYS_PATH: &str = "crates/platformd/tests/journeys/README.md";

/// The journeys of 0.1 (J1 to J10), which every later release walks too.
const FIRST_JOURNEYS: u32 = 10;

/// What the file says of one journey.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Journey {
    /// Not walked yet.
    Open,
    /// Every step passed.
    Pass,
    /// Released without a pass, on the owner's dated decision.
    Exception,
}

/// `release/uat.toml`, read.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Uat {
    release: String,
    /// Every journey of the release, in the order of [`required_journeys`].
    journeys: Vec<(String, Journey)>,
}

/// `YYYY-MM-DD`, a day that exists.
pub(crate) fn is_date(s: &str) -> bool {
    let shape = s.len() == 10
        && s.bytes().enumerate().all(|(i, b)| {
            if i == 4 || i == 7 {
                b == b'-'
            } else {
                b.is_ascii_digit()
            }
        });
    let part = |from: usize, to: usize| s.get(from..to).and_then(|p| p.parse::<u32>().ok());
    let (true, Some(year), Some(month), Some(day)) = (shape, part(0, 4), part(5, 7), part(8, 10))
    else {
        return false;
    };
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    year > 0 && (1..=days).contains(&day)
}

/// Whether `name` is a journey's name: `J7`, or a word in capitals (`J-DEV`).
fn is_journey(name: &str) -> bool {
    match name.strip_prefix("J-") {
        Some(word) => !word.is_empty() && word.bytes().all(|b| b.is_ascii_uppercase()),
        None => name.strip_prefix('J').is_some_and(|n| {
            !n.is_empty() && !n.starts_with('0') && n.bytes().all(|b| b.is_ascii_digit())
        }),
    }
}

/// The journeys a release needs a result for: J1 to J10, then each `## J...` heading of [`JOURNEYS_PATH`] (`page`).
pub(crate) fn required_journeys(page: &str) -> Result<Vec<String>, String> {
    let mut names: Vec<String> = (1..=FIRST_JOURNEYS).map(|n| format!("J{n}")).collect();
    let first = names.len();
    for heading in page
        .lines()
        .filter_map(|l| l.strip_prefix("##")?.trim_start().strip_prefix('J'))
    {
        let name = format!("J{}", heading.split_whitespace().next().unwrap_or(""));
        if !is_journey(&name) {
            return Err(format!(
                "{JOURNEYS_PATH}: the heading `## J{heading}` does not start with a journey's name (`J13`, `J-DEV`)"
            ));
        }
        if names.contains(&name) {
            return Err(format!(
                "{JOURNEYS_PATH}: {name} is there twice, or is one of J1 to J{FIRST_JOURNEYS}"
            ));
        }
        names.push(name);
    }
    if names.len() == first {
        return Err(format!("{JOURNEYS_PATH}: no `## J...` heading"));
    }
    Ok(names)
}

fn parse_journey(name: &str, value: &toml::Value) -> Result<Journey, String> {
    let table = value
        .as_table()
        .ok_or_else(|| format!("{UAT_PATH}: `{name}` must be a table"))?;
    let mut fields: BTreeMap<&str, &str> = BTreeMap::new();
    for (key, v) in table {
        if !["result", "reason", "date"].contains(&key.as_str()) {
            return Err(format!("{UAT_PATH}: {name}: unknown key `{key}`"));
        }
        let s = v
            .as_str()
            .ok_or_else(|| format!("{UAT_PATH}: {name}: `{key}` must be a string"))?;
        fields.insert(key, s);
    }
    let result = fields
        .get("result")
        .ok_or_else(|| format!("{UAT_PATH}: {name} has no `result`"))?;
    let journey = match *result {
        "" => Journey::Open,
        "pass" => Journey::Pass,
        "exception" => {
            if !fields.get("reason").is_some_and(|r| !r.trim().is_empty()) {
                return Err(format!("{UAT_PATH}: {name}: an exception needs a `reason`"));
            }
            if !fields.get("date").is_some_and(|d| is_date(d)) {
                return Err(format!(
                    "{UAT_PATH}: {name}: an exception needs a `date` (YYYY-MM-DD)"
                ));
            }
            return Ok(Journey::Exception);
        }
        other => {
            return Err(format!(
                "{UAT_PATH}: {name}: result `{other}` is not \"\", \"pass\" or \"exception\""
            ));
        }
    };
    if fields.len() > 1 {
        return Err(format!(
            "{UAT_PATH}: {name}: `reason` and `date` belong to an exception only"
        ));
    }
    Ok(journey)
}

/// Reads `release/uat.toml`. It must hold exactly the journeys of `required`; an unknown key fails.
pub(crate) fn parse_uat(text: &str, required: &[String]) -> Result<Uat, String> {
    let doc: toml::Table = toml::from_str(text).map_err(|e| format!("{UAT_PATH}: {e}"))?;
    if let Some(key) = doc
        .keys()
        .find(|k| *k != "release" && !required.contains(k))
    {
        return Err(format!(
            "{UAT_PATH}: unknown key `{key}` (the journeys are J1 to J{FIRST_JOURNEYS} and those of {JOURNEYS_PATH})"
        ));
    }
    let release = doc
        .get("release")
        .ok_or_else(|| format!("{UAT_PATH}: no `release`"))?
        .as_str()
        .filter(|v| crate::release::is_version(v) && !v.contains('-'))
        .ok_or_else(|| format!("{UAT_PATH}: `release` is not \"X.Y.Z\""))?
        .to_owned();
    let mut journeys = Vec::new();
    for name in required {
        let value = doc
            .get(name)
            .ok_or_else(|| format!("{UAT_PATH}: {name} is missing"))?;
        journeys.push((name.clone(), parse_journey(name, value)?));
    }
    Ok(Uat { release, journeys })
}

/// The `uat` line of `release-check` for `version`: what passed, or why the release may not go out.
pub(crate) fn uat_rule(version: &str, uat: &Uat) -> Result<String, String> {
    if version.contains('-') {
        return Ok(format!(
            "{version} is a pre-release: the journeys are walked on it, no result needed"
        ));
    }
    if uat.release != version {
        return Err(format!(
            "{UAT_PATH} holds the results of {}, not of {version}",
            uat.release
        ));
    }
    let named = |want: &Journey| -> Vec<String> {
        uat.journeys
            .iter()
            .filter(|(_, j)| j == want)
            .map(|(n, _)| n.clone())
            .collect()
    };
    let open = named(&Journey::Open);
    if !open.is_empty() {
        return Err(format!(
            "no result for {} ({UAT_PATH}): walk them on the release candidate, or record the owner's exception",
            open.join(", ")
        ));
    }
    let exceptions = named(&Journey::Exception);
    let passed = named(&Journey::Pass).len();
    Ok(if exceptions.is_empty() {
        format!("{passed} journeys passed")
    } else {
        format!(
            "{passed} journeys passed, exceptions: {}",
            exceptions.join(", ")
        )
    })
}

#[cfg(test)]
#[path = "release_uat_tests.rs"]
mod tests;
