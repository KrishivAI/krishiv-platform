// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Tests of the manual-test gate (`release_uat.rs`).
#![expect(clippy::unwrap_used, reason = "tests")]

use super::*;

const PASS: &str = "result = \"pass\"";

const PAGE: &str = "# Journeys\n\n## J13 Notebook (Sat 01-23)\n\ntext\n\n## J-DEV\n\n## Other\n";

fn required() -> Vec<String> {
    required_journeys(PAGE).unwrap()
}

/// A file for 0.2.0 whose journeys (J1 to J10, J13, J-DEV) pass, with `J<n>`'s body replaced by `body`.
fn file(n: u32, body: &str) -> String {
    let mut out = "release = \"0.2.0\"\n".to_owned();
    for name in required() {
        let own = name == format!("J{n}");
        out.push_str(&format!("[{name}]\n{}\n", if own { body } else { PASS }));
    }
    out
}

fn parse(text: &str) -> Result<Uat, String> {
    parse_uat(text, &required())
}

fn rule(text: &str, version: &str) -> Result<String, String> {
    uat_rule(version, &parse(text)?)
}

#[test]
fn a_release_needs_every_journey() {
    assert_eq!(rule(&file(1, PASS), "0.2.0").unwrap(), "12 journeys passed");
    let e = rule(&file(3, "result = \"\""), "0.2.0").unwrap_err();
    assert!(e.starts_with("no result for J3 ("), "{e}");
    let named = file(1, PASS).replace("[J-DEV]\nresult = \"pass\"", "[J-DEV]\nresult = \"\"");
    let e = rule(&named, "0.2.0").unwrap_err();
    assert!(e.starts_with("no result for J-DEV ("), "{e}");
}

#[test]
fn the_journeys_are_the_first_ten_and_those_of_the_page() {
    let names = required();
    assert_eq!(names.len(), 12);
    assert_eq!(names[9..], ["J10", "J13", "J-DEV"]);
    assert_eq!(
        required_journeys("##  J30 a\n### J31 b\n").unwrap()[10..],
        ["J30"]
    );
    for (page, why) in [
        ("# Journeys\n", "no `## J...` heading"),
        ("## J13 a\n## J13 b\n", "J13 is there twice"),
        ("## J4 a\n", "J4 is there twice"),
        ("## J13: a\n", "does not start"),
        ("## J013 a\n", "does not start"),
        ("## J a\n", "does not start"),
        ("## J- a\n", "does not start"),
        ("## J-dev a\n", "does not start"),
    ] {
        let e = required_journeys(page).unwrap_err();
        assert!(e.contains(why), "{page}: {e}");
    }
}

#[test]
fn an_exception_is_dated_and_named() {
    let ok = "result = \"exception\"\nreason = \"no tablet\"\ndate = \"2027-01-20\"";
    assert_eq!(
        rule(&file(9, ok), "0.2.0").unwrap(),
        "11 journeys passed, exceptions: J9"
    );
    for (bad, why) in [
        ("result = \"exception\"\ndate = \"2027-01-20\"", "`reason`"),
        (
            "result = \"exception\"\nreason = \" \"\ndate = \"2027-01-20\"",
            "`reason`",
        ),
        ("result = \"exception\"\nreason = \"x\"", "`date`"),
        (
            "result = \"exception\"\nreason = \"x\"\ndate = \"2027-13-20\"",
            "`date`",
        ),
        ("result = \"pass\"\nreason = \"x\"", "exception only"),
        ("result = \"\"\ndate = \"2027-01-20\"", "exception only"),
    ] {
        let e = parse(&file(9, bad)).unwrap_err();
        assert!(e.contains("J9") && e.contains(why), "{bad}: {e}");
    }
}

#[test]
fn a_pre_release_needs_no_result_but_a_readable_file() {
    assert!(rule(&file(1, "result = \"\""), "0.2.0-rc.1").is_ok());
    assert!(rule(&file(1, "result = \"ok\""), "0.2.0-rc.1").is_err());
}

#[test]
fn results_of_another_release_do_not_count() {
    let e = rule(&file(1, PASS), "0.3.0").unwrap_err();
    assert!(e.contains("results of 0.2.0, not of 0.3.0"), "{e}");
}

#[test]
fn a_file_it_cannot_trust_fails() {
    let good = file(1, PASS);
    for (text, why) in [
        (
            good.replace("[J4]\nresult = \"pass\"\n", ""),
            "J4 is missing",
        ),
        (
            good.replace("[J10]\nresult = \"pass\"\n", ""),
            "J10 is missing",
        ),
        (
            good.replace("[J-DEV]\nresult = \"pass\"\n", ""),
            "J-DEV is missing",
        ),
        (format!("{good}[J12]\n{PASS}\n"), "unknown key `J12`"),
        (format!("{good}[j13]\n{PASS}\n"), "unknown key `j13`"),
        (
            format!("note = \"x\"\n{good}"),
            "uat.toml: unknown key `note`",
        ),
        (format!("{good}note = \"x\"\n"), "J-DEV: unknown key `note`"),
        (good.replace("release = \"0.2.0\"\n", ""), "no `release`"),
        (good.replace("0.2.0", "0.2.0-rc.1"), "`release` is not"),
        (good.replace("0.2.0", "0.2"), "`release` is not"),
        (file(2, ""), "J2 has no `result`"),
        (file(2, "result = true"), "must be a string"),
        (
            format!(
                "J1 = \"pass\"\n{}",
                good.replace("[J1]\nresult = \"pass\"\n", "")
            ),
            "must be a table",
        ),
        ("release".to_owned(), UAT_PATH),
    ] {
        let e = parse(&text).unwrap_err();
        assert!(e.contains(why), "{why}: {e}");
    }
}

#[test]
fn the_committed_file_reads() {
    let text = include_str!("../../release/uat.toml");
    let page = include_str!("../../crates/platformd/tests/journeys/README.md");
    let uat = parse_uat(text, &required_journeys(page).unwrap()).unwrap();
    assert!(uat_rule("0.2.0-rc.1", &uat).is_ok());
}

#[test]
fn dates() {
    for good in ["2027-01-31", "2027-04-30", "2028-02-29", "2000-02-29"] {
        assert!(is_date(good), "{good}");
    }
    for bad in [
        "0000-01-01",
        "2027-1-31",
        "2027-00-10",
        "2027-13-10",
        "2027-01-00",
        "2027-01-32",
        "2027-04-31",
        "2027-02-29",
        "2100-02-29",
        "2027/01/31",
        "",
        "2027-01-3é",
    ] {
        assert!(!is_date(bad), "{bad}");
    }
}
