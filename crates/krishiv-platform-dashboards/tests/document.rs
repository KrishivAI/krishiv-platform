// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The dashboard document's validation and its JSON form.

use krishiv_platform_dashboards::document::{
    DOCUMENT_VERSION, Dashboard, DocumentError, GridPos, Panel, PanelSource, Refresh, Variable,
    VariableKind, Viz,
};

fn panel(id: &str, x: u32, y: u32, w: u32, h: u32) -> Panel {
    Panel {
        id: id.to_owned(),
        title: id.to_owned(),
        grid: GridPos { x, y, w, h },
        source: PanelSource::Sql {
            sql: "SELECT 1 AS n".to_owned(),
        },
        viz: Viz::Number {
            value: "n".to_owned(),
        },
    }
}

fn dashboard(panels: Vec<Panel>) -> Dashboard {
    Dashboard {
        version: DOCUMENT_VERSION,
        title: "Orders".to_owned(),
        compute: None,
        time_range: Some("last_24h".to_owned()),
        refresh: Refresh::Off,
        variables: vec![Variable {
            name: "region".to_owned(),
            label: "Region".to_owned(),
            kind: VariableKind::List {
                values: vec!["eu".to_owned(), "us".to_owned()],
            },
            default: Some("eu".to_owned()),
        }],
        panels,
    }
}

#[test]
fn a_dashboard_with_side_by_side_panels_is_valid() {
    let d = dashboard(vec![
        panel("revenue", 0, 0, 6, 4),
        panel("orders", 6, 0, 6, 4),
        panel("trend", 0, 4, 12, 6),
    ]);
    assert_eq!(d.validate(), Ok(()));
}

#[test]
fn overlapping_panels_are_refused_naming_both() {
    let d = dashboard(vec![
        panel("revenue", 0, 0, 6, 4),
        panel("orders", 5, 3, 6, 4),
    ]);
    assert_eq!(
        d.validate(),
        Err(DocumentError::Overlap(
            "revenue".to_owned(),
            "orders".to_owned()
        ))
    );
}

#[test]
fn a_panel_past_the_twelfth_column_or_without_size_is_refused() {
    assert_eq!(
        dashboard(vec![panel("wide", 6, 0, 7, 4)]).validate(),
        Err(DocumentError::Grid("wide".to_owned()))
    );
    assert_eq!(
        dashboard(vec![panel("flat", 0, 0, 4, 0)]).validate(),
        Err(DocumentError::Grid("flat".to_owned()))
    );
    assert_eq!(
        dashboard(vec![panel("far", u32::MAX, 0, 2, 1)]).validate(),
        Err(DocumentError::Grid("far".to_owned()))
    );
}

#[test]
fn names_are_lowercase_identifiers_and_unique() {
    assert_eq!(
        dashboard(vec![panel("Revenue", 0, 0, 1, 1)]).validate(),
        Err(DocumentError::Name("Revenue".to_owned()))
    );
    assert_eq!(
        dashboard(vec![panel("a", 0, 0, 1, 1), panel("a", 1, 0, 1, 1)]).validate(),
        Err(DocumentError::Duplicate("a".to_owned()))
    );
}

#[test]
fn a_text_panel_takes_no_query_and_a_chart_needs_one() {
    let mut text_with_sql = panel("note", 0, 0, 4, 2);
    text_with_sql.viz = Viz::Text {
        markdown: "Hello".to_owned(),
    };
    assert_eq!(
        dashboard(vec![text_with_sql]).validate(),
        Err(DocumentError::SourceViz("note".to_owned()))
    );
    let mut chart_without_rows = panel("chart", 0, 0, 4, 2);
    chart_without_rows.source = PanelSource::None {};
    assert_eq!(
        dashboard(vec![chart_without_rows]).validate(),
        Err(DocumentError::SourceViz("chart".to_owned()))
    );
}

#[test]
fn a_list_default_must_be_one_of_its_values() {
    let mut d = dashboard(vec![]);
    d.variables[0].default = Some("apac".to_owned());
    assert_eq!(
        d.validate(),
        Err(DocumentError::ListValues("region".to_owned()))
    );
}

#[test]
fn an_unknown_version_is_refused() {
    let mut d = dashboard(vec![]);
    d.version = DOCUMENT_VERSION + 1;
    assert_eq!(
        d.validate(),
        Err(DocumentError::Version(DOCUMENT_VERSION + 1))
    );
    d.version = 0;
    assert_eq!(d.validate(), Err(DocumentError::Version(0)));
}

#[test]
fn the_json_form_round_trips_and_refuses_unknown_fields() -> Result<(), serde_json::Error> {
    let d = dashboard(vec![panel("revenue", 0, 0, 6, 4)]);
    let json = serde_json::to_value(&d)?;
    assert_eq!(json["panels"][0]["source"]["type"], "sql");
    assert_eq!(json["variables"][0]["kind"]["type"], "list");
    assert_eq!(serde_json::from_value::<Dashboard>(json.clone())?, d);
    let mut extra = json;
    extra["colour"] = serde_json::json!("red");
    assert!(serde_json::from_value::<Dashboard>(extra).is_err());
    Ok(())
}

#[test]
fn saved_query_references_have_the_name_shape() {
    for bad in ["", "Orders; x", "1st", "orders-x"] {
        let mut by_panel = dashboard(vec![panel("revenue", 0, 0, 6, 4)]);
        by_panel.panels[0].source = PanelSource::SavedQuery {
            name: bad.to_owned(),
        };
        assert_eq!(
            by_panel.validate(),
            Err(DocumentError::Name(bad.to_owned())),
            "panel {bad:?}"
        );
        let mut by_variable = dashboard(vec![panel("revenue", 0, 0, 6, 4)]);
        by_variable.variables[0].kind = VariableKind::Query {
            saved_query: bad.to_owned(),
        };
        by_variable.variables[0].default = None;
        assert_eq!(
            by_variable.validate(),
            Err(DocumentError::Name(bad.to_owned())),
            "variable {bad:?}"
        );
    }
    let mut good = dashboard(vec![panel("revenue", 0, 0, 6, 4)]);
    good.panels[0].source = PanelSource::SavedQuery {
        name: "daily_orders".to_owned(),
    };
    good.variables[0].kind = VariableKind::Query {
        saved_query: "regions".to_owned(),
    };
    good.variables[0].default = None;
    assert_eq!(good.validate(), Ok(()));
}

#[test]
fn a_chart_names_its_columns() {
    let refused = [
        Viz::Number {
            value: " ".to_owned(),
        },
        Viz::Line {
            x: "day".to_owned(),
            y: Vec::new(),
        },
        Viz::Bar {
            x: String::new(),
            y: vec!["n".to_owned()],
        },
        Viz::Line {
            x: "day".to_owned(),
            y: vec!["n".to_owned(), String::new()],
        },
    ];
    for viz in refused {
        let mut d = dashboard(vec![panel("revenue", 0, 0, 6, 4)]);
        d.panels[0].viz = viz.clone();
        assert_eq!(
            d.validate(),
            Err(DocumentError::Columns("revenue".to_owned())),
            "{viz:?}"
        );
    }
    let mut d = dashboard(vec![panel("revenue", 0, 0, 6, 4)]);
    d.panels[0].viz = Viz::Bar {
        x: "region".to_owned(),
        y: vec!["n".to_owned()],
    };
    assert_eq!(d.validate(), Ok(()));
}

#[test]
fn panels_stay_within_the_grid_rows() {
    let last = dashboard(vec![panel("revenue", 0, 996, 6, 4)]);
    assert_eq!(last.validate(), Ok(()));
    let past = dashboard(vec![panel("revenue", 0, 997, 6, 4)]);
    assert_eq!(
        past.validate(),
        Err(DocumentError::Grid("revenue".to_owned()))
    );
}

#[test]
fn a_panel_needs_a_statement() {
    let too_long = "x".repeat((1 << 20) + 1);
    for bad in ["", " \n", too_long.as_str()] {
        let mut d = dashboard(vec![panel("revenue", 0, 0, 6, 4)]);
        d.panels[0].source = PanelSource::Sql {
            sql: bad.to_owned(),
        };
        assert_eq!(
            d.validate(),
            Err(DocumentError::PanelSql("revenue".to_owned())),
            "{} bytes",
            bad.len()
        );
    }
}

#[test]
fn a_form_without_fields_refuses_an_unknown_one() {
    for (good, bad) in [
        (
            r#"{"type": "table"}"#,
            r#"{"type": "table", "colour": "red"}"#,
        ),
        (
            r#"{"type": "none"}"#,
            r#"{"type": "none", "sql": "SELECT 1"}"#,
        ),
        (
            r#"{"type": "text"}"#,
            r#"{"type": "text", "values": ["a"]}"#,
        ),
    ] {
        let reads = |text: &str| match text {
            t if t.contains("table") => serde_json::from_str::<Viz>(t).is_ok(),
            t if t.contains("none") => serde_json::from_str::<PanelSource>(t).is_ok(),
            t => serde_json::from_str::<VariableKind>(t).is_ok(),
        };
        assert!(reads(good), "{good}");
        assert!(!reads(bad), "{bad}");
    }
}
