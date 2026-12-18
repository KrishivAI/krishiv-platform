// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Reading, saving and downloading a notebook file.
#![expect(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "a test fails by panicking"
)]

use krishiv_notebook_format::{
    CellId, CellKey, CellKind, CellRun, Document, FormatError, Language, MAX_SAVED_BYTES, ReadOnly,
    source_hash,
};
use proptest::prelude::*;
use serde_json::{Value, json};

fn bytes(value: &Value) -> Vec<u8> {
    serde_json::to_vec(value).unwrap()
}

fn read(value: &Value) -> Document {
    Document::read(&bytes(value)).unwrap()
}

fn saved(document: &Document) -> Value {
    serde_json::from_slice(&document.to_saved().unwrap()).unwrap()
}

fn code(id: &str, source: &str) -> Value {
    json!({"cell_type": "code", "id": id, "metadata": {}, "source": source, "outputs": [], "execution_count": null})
}

fn notebook(cells: &[Value]) -> Value {
    json!({"nbformat": 4, "nbformat_minor": 5, "metadata": {}, "cells": cells})
}

/// Ids `n0`, `n1`, …
fn numbered() -> impl FnMut() -> CellId {
    let mut next = 0;
    move || {
        next += 1;
        CellId::parse(&format!("n{}", next - 1)).unwrap()
    }
}

#[test]
fn a_saved_file_holds_no_output_count_or_widget_state() {
    let mut cell = code("a", "print('x')");
    cell["outputs"] =
        json!([{"output_type": "stream", "name": "stdout", "text": ["SECRET-OUTPUT\n"]}]);
    cell["execution_count"] = json!(7);
    let mut file = notebook(&[cell]);
    file["metadata"]["widgets"] =
        json!({"application/vnd.jupyter.widget-state+json": {"state": "SECRET-WIDGET"}});
    let document = read(&file);

    assert!(document.has_stored_outputs());
    assert_eq!(
        document.cells()[0].stored_outputs()[0]["text"],
        "SECRET-OUTPUT\n"
    );
    assert!(document.stored_widgets().is_some());
    assert!(!document.metadata().contains_key("widgets"));

    let text = String::from_utf8(document.to_saved().unwrap()).unwrap();
    assert!(!text.contains("SECRET"), "{text}");
    let file: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(file["cells"][0]["outputs"], json!([]));
    assert_eq!(file["cells"][0]["execution_count"], Value::Null);
    assert_eq!(file["nbformat_minor"], 5);
}

#[test]
fn outputs_of_a_cell_that_is_not_code_are_dropped() {
    let cell = json!({"cell_type": "markdown", "id": "a", "metadata": {}, "source": "x", "outputs": ["SECRET"],
        "execution_count": 3, "attachments": {"a.png": {"image/png": "AA"}}});
    let file = saved(&read(&notebook(&[cell])));
    assert_eq!(
        file["cells"][0],
        json!({"cell_type": "markdown", "id": "a", "metadata": {}, "source": ["x"],
            "attachments": {"a.png": {"image/png": "AA"}}})
    );
}

#[test]
fn a_4_4_file_is_keyed_by_position_until_it_has_ids() {
    let cell = json!({"cell_type": "code", "metadata": {}, "source": ["a\n", "b"], "outputs": [],
        "execution_count": null});
    let mut file = notebook(&[cell.clone(), cell]);
    file["nbformat_minor"] = json!(4);
    let mut document = read(&file);

    assert!(!document.has_ids());
    assert_eq!(document.cells()[0].source(), "a\nb");
    assert_eq!(document.key(1), Some(CellKey::Position(1)));
    assert_eq!(document.key(2), None);
    assert_eq!(document.to_saved(), Err(FormatError::NoCellIds));
    let download: Value = serde_json::from_slice(&document.to_download(|_| None).unwrap()).unwrap();
    assert_eq!(download["nbformat_minor"], 4);

    document.give_new_ids(numbered()).unwrap();
    let file = saved(&document);
    assert_eq!(file["nbformat_minor"], 5);
    assert_eq!(
        (&file["cells"][0]["id"], &file["cells"][1]["id"]),
        (&json!("n0"), &json!("n1"))
    );
}

#[test]
fn one_invalid_or_repeated_id_takes_every_id_away() {
    for ids in [["a", "a"], ["a", "b/../c"], ["a", ""]] {
        let document = read(&notebook(&ids.map(|id| code(id, ""))));
        assert!(
            document.cells().iter().all(|cell| cell.id().is_none()),
            "{ids:?}"
        );
    }
}

#[test]
fn a_source_of_ids_that_repeats_itself_changes_nothing() {
    let mut document = read(&notebook(&[code("a", ""), code("b", "")]));
    let before = document.clone();
    let same = CellId::parse("same").unwrap();
    assert_eq!(
        document.give_new_ids(|| same.clone()),
        Err(FormatError::NoCellIds)
    );
    assert_eq!(document, before);
}

#[test]
fn cell_ids_fit_in_a_path() {
    for good in ["a", "A-z_9", &"x".repeat(64)] {
        assert_eq!(CellId::parse(good).unwrap().as_str(), good);
    }
    for bad in ["", "a b", "a/b", "..", "a.b", "é", "a\n", &"x".repeat(65)] {
        assert_eq!(CellId::parse(bad), None, "{bad:?}");
    }
}

#[test]
fn a_file_that_is_no_notebook_is_refused_without_quoting_it() {
    let with = |key: &str, value: Value| {
        let mut file = notebook(&[]);
        file[key] = value;
        bytes(&file)
    };
    let cell = |cell: Value| bytes(&notebook(&[cell]));
    for (file, says) in [
        (b"# SECRET".to_vec(), "not JSON"),
        (b"{\"SECRET\": ".to_vec(), "not JSON"),
        (b"[\"SECRET\"]".to_vec(), "not a JSON object"),
        (with("nbformat", json!(3)), "nbformat 3.5"),
        (with("nbformat_minor", json!(3)), "nbformat 4.3"),
        (with("nbformat", json!("SECRET")), "nbformat is missing"),
        (with("cells", json!("SECRET")), "cells is not a list"),
        (
            with("metadata", json!(["SECRET"])),
            "metadata is not an object",
        ),
        (
            with("metadata", json!({"krishiv": "SECRET"})),
            "metadata.krishiv is not an object",
        ),
        (
            with("metadata", json!({"krishiv": {"format_version": "SECRET"}})),
            "format_version",
        ),
        (cell(json!("SECRET")), "cells[0] is not an object"),
        (
            cell(json!({"cell_type": "SECRET", "source": ""})),
            "cells[0].cell_type",
        ),
        (
            cell(json!({"cell_type": "code", "source": [1, "SECRET"]})),
            "cells[0].source",
        ),
        (
            cell(json!({"cell_type": "code", "source": "", "outputs": "SECRET"})),
            "cells[0].outputs",
        ),
        (
            cell(json!({"cell_type": "code", "source": "", "metadata": "SECRET"})),
            "cells[0].metadata",
        ),
    ] {
        let error = Document::read(&file).unwrap_err();
        assert_eq!(error.class(), "KRISHIV_NOTEBOOK_INVALID");
        let text = error.to_string();
        assert!(
            text.contains(says) && !text.contains("SECRET"),
            "{says}: {text}"
        );
    }
}

#[test]
fn a_newer_format_opens_read_only() {
    let mut file = notebook(&[code("a", "1")]);
    file["metadata"]["krishiv"] = json!({"format_version": 2});
    let document = read(&file);
    let reason = ReadOnly::NewerFormat { version: 2 };
    assert_eq!(document.read_only(), Some(reason));
    assert_eq!(document.to_saved(), Err(FormatError::ReadOnly(reason)));
    let download: Value = serde_json::from_slice(&document.to_download(|_| None).unwrap()).unwrap();
    assert_eq!(download["metadata"]["krishiv"]["format_version"], 2);
}

#[test]
fn a_file_over_16_mib_opens_read_only_and_none_is_written() {
    let document = read(&notebook(&[code("a", &"x".repeat(MAX_SAVED_BYTES))]));
    assert!(
        matches!(document.read_only(), Some(ReadOnly::TooLarge { bytes }) if bytes > MAX_SAVED_BYTES)
    );
    assert_eq!(
        document.to_saved().unwrap_err().class(),
        "KRISHIV_NOTEBOOK_TOO_LARGE"
    );

    // Under the limit as it came, over it as it is written: every short line becomes an entry of its own.
    let document = read(&notebook(&[code("a", &"\n".repeat(MAX_SAVED_BYTES / 4))]));
    assert_eq!(document.read_only(), None);
    assert!(
        matches!(document.to_saved(), Err(FormatError::TooLarge { bytes }) if bytes > MAX_SAVED_BYTES)
    );
}

#[test]
fn a_download_has_the_runs_it_is_given_and_not_the_stored_outputs() {
    let mut cell = code("a", "1");
    cell["outputs"] = json!([{"output_type": "stream", "name": "stdout", "text": "STORED"}]);
    let document = read(&notebook(&[cell, code("b", "2")]));
    let mine = json!({"output_type": "stream", "name": "stdout", "text": "mine"});
    let file = document
        .to_download(|key| {
            let CellKey::Id(id) = key else { return None };
            (id.as_str() == "b").then(|| CellRun {
                outputs: vec![mine.clone()],
                execution_count: Some(4),
            })
        })
        .unwrap();
    let file: Value = serde_json::from_slice(&file).unwrap();
    assert_eq!(file["cells"][0]["outputs"], json!([]));
    assert_eq!(file["cells"][1]["outputs"], json!([mine]));
    assert_eq!(file["cells"][1]["execution_count"], 4);
}

#[test]
fn stored_text_is_joined_and_json_data_is_not() {
    let mut cell = code("a", "");
    cell["outputs"] = json!([{"output_type": "display_data", "metadata": {}, "data": {
        "text/plain": ["a\n", "b"],
        "application/json": ["a", "b"],
        "application/vnd.x+json; v=1": ["a", "b"],
    }}]);
    let document = read(&notebook(&[cell]));
    let data = &document.cells()[0].stored_outputs()[0]["data"];
    assert_eq!(data["text/plain"], "a\nb");
    assert_eq!(data["application/json"], json!(["a", "b"]));
    assert_eq!(data["application/vnd.x+json; v=1"], json!(["a", "b"]));
}

#[test]
fn a_cells_language_is_its_own_else_the_kernels() {
    let mut sql = code("a", "select 1");
    sql["metadata"] = json!({"krishiv": {"language": "sql"}});
    let mut file = notebook(&[sql, code("b", "1")]);
    file["metadata"] = json!({"language_info": {"name": "R"}});
    let document = read(&file);
    assert_eq!(
        document.language_of(&document.cells()[0]),
        Some(Language::Sql)
    );
    assert_eq!(
        document.language_of(&document.cells()[1]),
        Some(Language::Other("R".into()))
    );

    file["metadata"]["kernelspec"] = json!({"name": "python3", "language": "Python"});
    assert_eq!(read(&file).default_language(), Some(Language::Python));
    assert_eq!(read(&notebook(&[])).default_language(), None);
}

#[test]
fn unknown_fields_and_a_later_minor_version_are_kept() {
    let mut cell = code("a", "");
    cell["later"] = json!({"x": 1});
    let mut file = notebook(&[cell]);
    file["nbformat_minor"] = json!(6);
    file["more"] = json!([1]);
    let file = saved(&read(&file));
    assert_eq!(
        (&file["nbformat_minor"], &file["more"]),
        (&json!(6), &json!([1]))
    );
    assert_eq!(file["cells"][0]["later"], json!({"x": 1}));
}

#[test]
fn the_layout_is_jupyters() {
    let document = read(&notebook(&[
        json!({"cell_type": "markdown", "id": "a", "metadata": {}, "source": "x\ny"}),
    ]));
    let expected = r#"{
 "cells": [
  {
   "cell_type": "markdown",
   "id": "a",
   "metadata": {},
   "source": [
    "x\n",
    "y"
   ]
  }
 ],
 "metadata": {},
 "nbformat": 4,
 "nbformat_minor": 5
}
"#;
    assert_eq!(
        String::from_utf8(document.to_saved().unwrap()).unwrap(),
        expected
    );
}

#[test]
fn the_source_hash_is_sha_256_of_the_unchanged_text() {
    assert_eq!(
        source_hash("abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_ne!(source_hash("abc"), source_hash("abc\n"));
}

proptest! {
    #[test]
    fn any_source_survives_a_save(sources in prop::collection::vec("(?s).{0,40}", 0..6)) {
        let cells: Vec<_> = sources.iter().enumerate().map(|(i, s)| code(&format!("c{i}"), s)).collect();
        let first = read(&notebook(&cells)).to_saved().unwrap();
        let again = Document::read(&first).unwrap();
        let read_back: Vec<_> = again.cells().iter().map(|c| c.source().to_owned()).collect();
        prop_assert_eq!(read_back, sources);
        prop_assert!(again.cells().iter().all(|c| c.kind() == CellKind::Code));
        prop_assert_eq!(again.to_saved().unwrap(), first);
    }

    #[test]
    fn no_bytes_make_it_panic(bytes in prop::collection::vec(any::<u8>(), 0..200)) {
        let _ = Document::read(&bytes);
    }
}
