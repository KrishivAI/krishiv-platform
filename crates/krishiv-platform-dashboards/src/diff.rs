// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What changed between two versions of a document, computed on read.
//!
//! The changes are listed by path. A list whose items all have a distinct `id` or `name` (panels, variables,
//! parameters) is compared by it, so moving a panel is one `moved` change and not a change of every panel after
//! it; one added elsewhere than at the end gives the `moved` change beside its `added`. A text of several lines (a
//! statement, Markdown) also gets a line diff with three lines around each change.

use std::collections::BTreeSet;

use serde::Serialize;
use serde_json::Value;

/// Lines kept around a changed line.
const CONTEXT: usize = 3;

/// The most line pairs compared (about 2,000 by 2,000 lines, once equal starts and ends are cut). Past it the
/// middle is shown as removed and added whole, so one request's work and memory stay bounded.
const MAX_PAIRS: usize = 4_000_000;

/// What a change did.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    /// The path is new.
    Added,
    /// The path is gone.
    Removed,
    /// The path's value is another.
    Changed,
    /// The list's items are in another order than the first version's kept items with the new ones after them.
    /// `before` and `after` hold each version's whole order, by `id` or `name`.
    Moved,
}

/// One change between two versions.
#[derive(Clone, Debug, PartialEq, Serialize, utoipa::ToSchema)]
pub struct Change {
    /// Where: the field names from the document's root, each after a `/`; an item of a list by its `id` or `name`,
    /// else by its position from 0 (`/panels/revenue/source/sql`).
    pub path: String,
    /// What happened there.
    pub kind: ChangeKind,
    /// The value in the version compared from; absent where there was none, and for a text whose `lines` tell the whole
    /// change. They do not when the two texts end their lines in different ways: then both values are here too.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<Value>,
    /// The value in the version compared to; absent as `before` is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<Value>,
    /// The line diff of a text of several lines; empty when only the ends of its lines changed.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lines: Vec<DiffLine>,
}

/// What happened to a line.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LineKind {
    /// In both versions.
    Same,
    /// Only in the version compared to.
    Added,
    /// Only in the version compared from.
    Removed,
}

/// One line of a text's diff. Lines far from a change are left out: the numbers show the gap.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct DiffLine {
    /// What happened to it.
    pub kind: LineKind,
    /// Its number in the version compared from, from 1.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<u32>,
    /// Its number in the version compared to, from 1.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<u32>,
    /// The line.
    pub text: String,
}

/// The changes from `before` to `after`, in the order of their paths' first difference.
#[must_use]
pub fn diff(before: &Value, after: &Value) -> Vec<Change> {
    let mut out = Vec::new();
    walk("", before, after, &mut out);
    out
}

fn change(path: &str, kind: ChangeKind, before: Option<&Value>, after: Option<&Value>) -> Change {
    Change {
        path: path.to_owned(),
        kind,
        before: before.cloned(),
        after: after.cloned(),
        lines: Vec::new(),
    }
}

fn walk(path: &str, before: &Value, after: &Value, out: &mut Vec<Change>) {
    match (before, after) {
        (b, a) if b == a => {}
        (Value::Object(b), Value::Object(a)) => {
            let names: BTreeSet<&String> = b.keys().chain(a.keys()).collect();
            for name in names {
                step(&format!("{path}/{name}"), b.get(name), a.get(name), out);
            }
        }
        (Value::Array(b), Value::Array(a)) => lists(path, b, a, out),
        (Value::String(b), Value::String(a)) if b.contains('\n') || a.contains('\n') => {
            // No line shows how it ends: both texts whole unless they end their lines in the same one way.
            let whole = line_ends(b).is_none_or(|ends| line_ends(a) != Some(ends));
            out.push(Change {
                lines: line_diff(b, a),
                ..change(
                    path,
                    ChangeKind::Changed,
                    whole.then_some(before),
                    whole.then_some(after),
                )
            });
        }
        (b, a) => out.push(change(path, ChangeKind::Changed, Some(b), Some(a))),
    }
}

/// One path that either side may lack.
fn step(path: &str, before: Option<&Value>, after: Option<&Value>, out: &mut Vec<Change>) {
    match (before, after) {
        (Some(b), Some(a)) => walk(path, b, a, out),
        (Some(_), None) => out.push(change(path, ChangeKind::Removed, before, None)),
        (None, Some(_)) => out.push(change(path, ChangeKind::Added, None, after)),
        (None, None) => {}
    }
}

fn lists(path: &str, before: &[Value], after: &[Value], out: &mut Vec<Change>) {
    let (Some(b), Some(a)) = (keys(before), keys(after)) else {
        for i in 0..before.len().max(after.len()) {
            step(&format!("{path}/{i}"), before.get(i), after.get(i), out);
        }
        return;
    };
    let at = |keys: &[&str], items: &'_ [Value], key: &str| {
        keys.iter()
            .position(|k| *k == key)
            .and_then(|i| items.get(i).cloned())
    };
    // The order that the removed and added items alone tell: what is kept, then what is new.
    let kept = b.iter().filter(|k| a.contains(k));
    let told = kept.chain(a.iter().filter(|k| !b.contains(k)));
    if !told.eq(a.iter()) {
        out.push(change(
            path,
            ChangeKind::Moved,
            Some(&Value::from(b.clone())),
            Some(&Value::from(a.clone())),
        ));
    }
    for key in b.iter().chain(a.iter().filter(|k| !b.contains(k))) {
        step(
            &format!("{path}/{key}"),
            at(&b, before, key).as_ref(),
            at(&a, after, key).as_ref(),
            out,
        );
    }
}

/// The items' `id`s or `name`s when every item has one and no two share it.
fn keys(items: &[Value]) -> Option<Vec<&str>> {
    ["id", "name"].into_iter().find_map(|field| {
        let keys: Vec<&str> = items
            .iter()
            .map(|item| item.get(field).and_then(Value::as_str))
            .collect::<Option<_>>()?;
        let distinct: BTreeSet<&str> = keys.iter().copied().collect();
        (distinct.len() == keys.len()).then_some(keys)
    })
}

/// How a text ends its lines: whether with `\r\n`, and whether its last line is ended too. `None` when it mixes `\r\n`
/// and `\n`.
fn line_ends(text: &str) -> Option<(bool, bool)> {
    let (all, windows) = (text.matches('\n').count(), text.matches("\r\n").count());
    (windows == 0 || windows == all).then(|| (windows > 0, text.ends_with('\n')))
}

/// The line diff of two texts, without the lines more than [`CONTEXT`] away from a change.
fn line_diff(before: &str, after: &str) -> Vec<DiffLine> {
    let b: Vec<&str> = before.lines().collect();
    let a: Vec<&str> = after.lines().collect();
    let start = b.iter().zip(&a).take_while(|(x, y)| x == y).count();
    let end = b[start..]
        .iter()
        .rev()
        .zip(a[start..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let (mid_b, mid_a) = (&b[start..b.len() - end], &a[start..a.len() - end]);

    let mut kinds = vec![LineKind::Same; start];
    kinds.extend(middle(mid_b, mid_a));
    kinds.extend(std::iter::repeat_n(LineKind::Same, end));

    let (mut i, mut j) = (0, 0);
    let mut all = Vec::with_capacity(kinds.len());
    for kind in &kinds {
        let (old, new) = (*kind != LineKind::Added, *kind != LineKind::Removed);
        let text = if old { b.get(i) } else { a.get(j) };
        all.push(DiffLine {
            kind: *kind,
            before: old.then(|| number(i)),
            after: new.then(|| number(j)),
            text: text.copied().unwrap_or_default().to_owned(),
        });
        i += usize::from(old);
        j += usize::from(new);
    }
    let near = |at: usize| {
        let window = at.saturating_sub(CONTEXT)..(at + CONTEXT + 1).min(kinds.len());
        kinds[window].iter().any(|k| *k != LineKind::Same)
    };
    all.into_iter()
        .enumerate()
        .filter(|(at, _)| near(*at))
        .map(|(_, line)| line)
        .collect()
}

fn number(index: usize) -> u32 {
    u32::try_from(index + 1).unwrap_or(u32::MAX)
}

/// The kinds of the lines between the equal start and the equal end, by their longest common subsequence.
fn middle(b: &[&str], a: &[&str]) -> Vec<LineKind> {
    let whole = || {
        let mut kinds = vec![LineKind::Removed; b.len()];
        kinds.extend(std::iter::repeat_n(LineKind::Added, a.len()));
        kinds
    };
    if b.is_empty() || a.is_empty() || b.len().saturating_mul(a.len()) > MAX_PAIRS {
        return whole();
    }
    let width = a.len() + 1;
    // `common[i * width + j]`: the longest common subsequence of `b[i..]` and `a[j..]`.
    let mut common = vec![0u32; (b.len() + 1) * width];
    for i in (0..b.len()).rev() {
        for j in (0..a.len()).rev() {
            common[i * width + j] = if b[i] == a[j] {
                common[(i + 1) * width + j + 1] + 1
            } else {
                common[(i + 1) * width + j].max(common[i * width + j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut kinds = Vec::with_capacity(b.len() + a.len());
    while i < b.len() && j < a.len() {
        if b[i] == a[j] {
            kinds.push(LineKind::Same);
            i += 1;
            j += 1;
        } else if common[(i + 1) * width + j] >= common[i * width + j + 1] {
            kinds.push(LineKind::Removed);
            i += 1;
        } else {
            kinds.push(LineKind::Added);
            j += 1;
        }
    }
    kinds.extend(std::iter::repeat_n(LineKind::Removed, b.len() - i));
    kinds.extend(std::iter::repeat_n(LineKind::Added, a.len() - j));
    kinds
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn paths(changes: &[Change]) -> Vec<(&str, ChangeKind)> {
        changes.iter().map(|c| (c.path.as_str(), c.kind)).collect()
    }

    #[test]
    fn equal_documents_have_no_changes() {
        let d = json!({"title": "x", "panels": [{"id": "a"}]});
        assert!(diff(&d, &d).is_empty());
    }

    #[test]
    fn a_change_of_line_ends_only_gives_both_texts() {
        for (b, a) in [("a\nb", "a\nb\n"), ("a\r\nb", "a\nb")] {
            let changes = diff(&json!({ "sql": b }), &json!({ "sql": a }));
            assert_eq!(paths(&changes), [("/sql", ChangeKind::Changed)]);
            assert_eq!(changes[0].before, Some(json!(b)));
            assert_eq!(changes[0].after, Some(json!(a)));
            assert!(changes[0].lines.is_empty());
        }
    }

    #[test]
    fn a_change_of_line_ends_beside_a_changed_line_gives_both_texts_and_the_lines() {
        for (b, a) in [
            ("a\r\nb", "a\nc"),
            ("a\nb", "a\nc\n"),
            ("a\r\nb\nc", "a\nb\r\nd"),
        ] {
            let changes = diff(&json!({ "sql": b }), &json!({ "sql": a }));
            assert_eq!(changes[0].before, Some(json!(b)));
            assert_eq!(changes[0].after, Some(json!(a)));
            assert!(!changes[0].lines.is_empty());
        }
        for (b, a) in [("a\nb", "a\nb\nc"), ("a", "a\nb"), ("a\r\nb", "a\r\nc")] {
            let changes = diff(&json!({ "sql": b }), &json!({ "sql": a }));
            assert_eq!((&changes[0].before, &changes[0].after), (&None, &None));
            assert!(!changes[0].lines.is_empty());
        }
    }

    #[test]
    fn a_panel_added_elsewhere_than_at_the_end_gives_both_orders() {
        let panels = |ids: &[&str]| {
            let panels: Vec<Value> = ids.iter().map(|id| json!({ "id": id })).collect();
            json!({ "panels": panels })
        };
        let before = panels(&["a", "b"]);
        assert_eq!(
            paths(&diff(&before, &panels(&["a", "b", "c"]))),
            [("/panels/c", ChangeKind::Added)]
        );
        for order in [["c", "a", "b"], ["a", "c", "b"]] {
            let changes = diff(&before, &panels(&order));
            assert_eq!(
                paths(&changes),
                [
                    ("/panels", ChangeKind::Moved),
                    ("/panels/c", ChangeKind::Added)
                ]
            );
            assert_eq!(changes[0].before, Some(json!(["a", "b"])));
            assert_eq!(changes[0].after, Some(json!(order)));
        }
        assert_eq!(
            paths(&diff(&before, &panels(&["b"]))),
            [("/panels/a", ChangeKind::Removed)]
        );
    }

    #[test]
    fn panels_are_compared_by_id_and_a_move_is_one_change() {
        let before =
            json!({"panels": [{"id": "a", "title": "A"}, {"id": "b", "title": "B"}, {"id": "c"}]});
        let after =
            json!({"panels": [{"id": "b", "title": "B2"}, {"id": "a", "title": "A"}, {"id": "d"}]});
        assert_eq!(
            paths(&diff(&before, &after)),
            [
                ("/panels", ChangeKind::Moved),
                ("/panels/b/title", ChangeKind::Changed),
                ("/panels/c", ChangeKind::Removed),
                ("/panels/d", ChangeKind::Added),
            ]
        );
    }

    #[test]
    fn a_list_without_distinct_keys_is_compared_by_position() {
        let before = json!({"values": ["eu", "us"]});
        let after = json!({"values": ["eu", "uk", "us"]});
        assert_eq!(
            paths(&diff(&before, &after)),
            [
                ("/values/1", ChangeKind::Changed),
                ("/values/2", ChangeKind::Added)
            ]
        );
    }

    #[test]
    fn a_statement_gets_its_changed_lines_with_three_around() {
        let lines: Vec<String> = (1..=20).map(|n| format!("line {n}")).collect();
        let before = lines.join("\n");
        let after = before.replace("line 10\n", "line ten\n");
        let changes = diff(&json!({"sql": before}), &json!({"sql": after}));
        assert_eq!(paths(&changes), [("/sql", ChangeKind::Changed)]);
        assert_eq!((&changes[0].before, &changes[0].after), (&None, &None));
        let shown: Vec<_> = changes[0]
            .lines
            .iter()
            .map(|l| (l.kind, l.before, l.after))
            .collect();
        let same = |n| (LineKind::Same, Some(n), Some(n));
        assert_eq!(
            shown,
            [
                same(7),
                same(8),
                same(9),
                (LineKind::Removed, Some(10), None),
                (LineKind::Added, None, Some(10)),
                same(11),
                same(12),
                same(13),
            ]
        );
        assert_eq!(changes[0].lines[4].text, "line ten");
    }

    #[test]
    fn the_line_diff_rebuilds_both_texts() {
        let (before, after) = ("a\nb\nc\nd", "b\nx\nd\ne");
        let lines = line_diff(before, after);
        let side = |skip: LineKind| {
            lines
                .iter()
                .filter(|l| l.kind != skip)
                .map(|l| l.text.as_str())
                .collect::<Vec<_>>()
                .join("\n")
        };
        assert_eq!(side(LineKind::Added), before);
        assert_eq!(side(LineKind::Removed), after);
    }

    #[test]
    fn two_long_unlike_texts_are_shown_whole_and_not_compared() {
        let text = |word: &str| {
            (0..2_100)
                .map(|n| format!("{word} {n}"))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let lines = line_diff(&text("a"), &text("b"));
        assert_eq!(lines.len(), 4_200);
        assert!(lines[..2_100].iter().all(|l| l.kind == LineKind::Removed));
    }
}
