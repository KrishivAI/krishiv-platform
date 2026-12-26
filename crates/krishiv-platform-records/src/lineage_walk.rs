// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The reader's walk over lineage: breadth first from one node, showing only what the
//! reader may see.
//!
//! - A node the reader may not see is absent. A path between two visible nodes that passes only through absent
//!   ones is one **dashed** pair, with no count and no names, and only when no direct edge joins the two.
//! - A dashed pair counts one step of depth. It passes at most [`Limits::hidden_per_edge`] absent nodes, which no
//!   request can set.
//! - [`Limits::max_nodes`] and `truncated` count visible nodes only. Work on absent nodes is bounded apart, by
//!   [`Limits::hidden_work`], and is not reported.

use std::collections::{BTreeMap, BTreeSet};

use krishiv_platform_types::ApiError;

/// Which way the edges are followed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Direction {
    /// Towards what a node was made from.
    Up,
    /// Towards what was made from a node.
    Down,
}

/// The bounds of one walk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Limits {
    /// The absent nodes one dashed pair may pass.
    pub hidden_per_edge: usize,
    /// The visible nodes of an answer.
    pub max_nodes: usize,
    /// The absent nodes all dashed pairs of one direction of a walk may visit between them.
    pub hidden_work: usize,
}

impl Limits {
    /// What the API runs with.
    pub(crate) const API: Self = Self {
        hidden_per_edge: 20,
        max_nodes: 1_000,
        hidden_work: 100_000,
    };
}

/// The graph a walk reads, with the reader's rights applied by [`Graph::visible`].
pub(crate) trait Graph {
    /// For each of `nodes`, its neighbours in `direction`. A node with none may be left out.
    async fn neighbours(
        &mut self,
        direction: Direction,
        nodes: &[String],
    ) -> Result<BTreeMap<String, BTreeSet<String>>, ApiError>;

    /// Which of `nodes` the reader may see. Each node is asked once per walk.
    async fn visible(&mut self, nodes: &[String]) -> Result<BTreeSet<String>, ApiError>;
}

/// What a walk found. Edges are always written source first, whichever way they were followed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Walked {
    /// The visible nodes, the start among them.
    pub nodes: BTreeSet<String>,
    /// The edges between two of `nodes`.
    pub edges: BTreeSet<(String, String)>,
    /// The pairs of `nodes` joined only through absent nodes.
    pub dashed: BTreeSet<(String, String)>,
    /// Whether a visible node was left out for [`Limits::max_nodes`].
    pub truncated: bool,
}

/// The neighbours and the rights read so far.
struct Cache<'g, G> {
    graph: &'g mut G,
    neighbours: BTreeMap<(Direction2, String), BTreeSet<String>>,
    seen: BTreeMap<String, bool>,
}

/// [`Direction`] as a map key.
type Direction2 = bool;

impl<G: Graph> Cache<'_, G> {
    /// Reads the neighbours of `nodes` and the rights on them, each once.
    async fn load(
        &mut self,
        direction: Direction,
        nodes: &BTreeSet<String>,
    ) -> Result<(), ApiError> {
        let up = direction == Direction::Up;
        let missing: Vec<String> = nodes
            .iter()
            .filter(|node| !self.neighbours.contains_key(&(up, (*node).clone())))
            .cloned()
            .collect();
        if missing.is_empty() {
            return Ok(());
        }
        let mut found = self.graph.neighbours(direction, &missing).await?;
        let unknown: BTreeSet<String> = found
            .values()
            .flatten()
            .filter(|node| !self.seen.contains_key(*node))
            .cloned()
            .collect();
        if !unknown.is_empty() {
            let unknown: Vec<String> = unknown.into_iter().collect();
            let visible = self.graph.visible(&unknown).await?;
            for node in unknown {
                let may = visible.contains(&node);
                self.seen.insert(node, may);
            }
        }
        for node in missing {
            let next = found.remove(&node).unwrap_or_default();
            self.neighbours.insert((up, node), next);
        }
        Ok(())
    }

    fn next(&self, direction: Direction, node: &str) -> impl Iterator<Item = &String> {
        self.neighbours
            .get(&(direction == Direction::Up, node.to_owned()))
            .into_iter()
            .flatten()
    }

    fn may_see(&self, node: &str) -> bool {
        self.seen.get(node).copied().unwrap_or(false)
    }
}

/// Walks from `start`, which the caller has already found visible, `depth` visible steps in each of `directions`.
///
/// # Errors
///
/// The graph's.
pub(crate) async fn walk<G: Graph>(
    graph: &mut G,
    start: &str,
    directions: &[Direction],
    depth: usize,
    limits: Limits,
) -> Result<Walked, ApiError> {
    let mut cache = Cache {
        graph,
        neighbours: BTreeMap::new(),
        seen: BTreeMap::from([(start.to_owned(), true)]),
    };
    let mut walked = Walked::default();
    walked.nodes.insert(start.to_owned());
    for &direction in directions {
        // A budget each, so that what is upstream does not decide what is shown downstream.
        let mut hidden_left = limits.hidden_work;
        let mut reached: BTreeSet<String> = BTreeSet::from([start.to_owned()]);
        let mut frontier: Vec<String> = vec![start.to_owned()];
        for _ in 0..depth {
            if frontier.is_empty() {
                break;
            }
            let found = step(&mut cache, direction, &frontier, limits, &mut hidden_left).await?;
            let mut next = BTreeSet::new();
            // Direct edges first, so that the node cap keeps a node on a solid edge over one behind a dashed one.
            for dashed in [false, true] {
                for (from, to, through_hidden) in &found {
                    if *through_hidden != dashed {
                        continue;
                    }
                    if !walked.nodes.contains(to) {
                        if walked.nodes.len() >= limits.max_nodes {
                            walked.truncated = true;
                            continue;
                        }
                        walked.nodes.insert(to.clone());
                    }
                    if reached.insert(to.clone()) {
                        next.insert(to.clone());
                    }
                    let edge = match direction {
                        Direction::Down => (from.clone(), to.clone()),
                        Direction::Up => (to.clone(), from.clone()),
                    };
                    if dashed {
                        walked.dashed.insert(edge);
                    } else {
                        walked.edges.insert(edge);
                    }
                }
            }
            frontier = next.into_iter().collect();
        }
    }
    // A direct edge found in one direction outranks a dashed pair found in the other.
    walked.dashed.retain(|pair| !walked.edges.contains(pair));
    Ok(walked)
}

/// The visible nodes one step from `frontier`: `(from, to, through absent nodes)`.
async fn step<G: Graph>(
    cache: &mut Cache<'_, G>,
    direction: Direction,
    frontier: &[String],
    limits: Limits,
    hidden_left: &mut usize,
) -> Result<Vec<(String, String, bool)>, ApiError> {
    cache
        .load(direction, &frontier.iter().cloned().collect())
        .await?;
    let mut found = Vec::new();
    // Per source: the absent nodes reached so far, and those of the last hop.
    let mut walks: Vec<(&String, BTreeSet<String>, Vec<String>)> = Vec::new();
    let mut direct: Vec<BTreeSet<String>> = Vec::new();
    for from in frontier {
        let mut near = BTreeSet::new();
        let mut hidden = Vec::new();
        for to in cache.next(direction, from) {
            if cache.may_see(to) {
                near.insert(to.clone());
                found.push((from.clone(), to.clone(), false));
            } else if *hidden_left > 0 && limits.hidden_per_edge > 0 {
                *hidden_left -= 1;
                hidden.push(to.clone());
            }
        }
        walks.push((from, hidden.iter().cloned().collect(), hidden));
        direct.push(near);
    }
    // `last` holds the absent nodes that are `hop` absent nodes from their source.
    for hop in 1..=limits.hidden_per_edge {
        let wanted: BTreeSet<String> = walks
            .iter()
            .flat_map(|(_, _, last)| last.iter().cloned())
            .collect();
        if wanted.is_empty() {
            break;
        }
        cache.load(direction, &wanted).await?;
        for ((from, hidden, last), near) in walks.iter_mut().zip(&mut direct) {
            let mut after = Vec::new();
            for node in std::mem::take(last) {
                for to in cache.next(direction, &node) {
                    if cache.may_see(to) {
                        if near.insert(to.clone()) {
                            found.push(((*from).clone(), to.clone(), true));
                        }
                    } else if hop < limits.hidden_per_edge
                        && *hidden_left > 0
                        && hidden.insert(to.clone())
                    {
                        *hidden_left -= 1;
                        after.push(to.clone());
                    }
                }
            }
            *last = after;
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    struct Made {
        edges: BTreeSet<(String, String)>,
        hidden: BTreeSet<String>,
    }

    impl Graph for Made {
        async fn neighbours(
            &mut self,
            direction: Direction,
            nodes: &[String],
        ) -> Result<BTreeMap<String, BTreeSet<String>>, ApiError> {
            let mut found: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
            for (source, target) in &self.edges {
                let (from, to) = match direction {
                    Direction::Down => (source, target),
                    Direction::Up => (target, source),
                };
                if nodes.contains(from) {
                    found.entry(from.clone()).or_default().insert(to.clone());
                }
            }
            Ok(found)
        }

        async fn visible(&mut self, nodes: &[String]) -> Result<BTreeSet<String>, ApiError> {
            Ok(nodes
                .iter()
                .filter(|node| !self.hidden.contains(*node))
                .cloned()
                .collect())
        }
    }

    fn name(node: usize) -> String {
        format!("n{node:02}")
    }

    fn made(edges: &[(usize, usize)], hidden: &[usize]) -> Made {
        Made {
            edges: edges.iter().map(|&(a, b)| (name(a), name(b))).collect(),
            hidden: hidden.iter().map(|&n| name(n)).collect(),
        }
    }

    #[expect(clippy::panic, reason = "a test helper")]
    fn run(
        graph: &mut Made,
        start: usize,
        directions: &[Direction],
        depth: usize,
        limits: Limits,
    ) -> Walked {
        let runtime = tokio::runtime::Builder::new_current_thread().build();
        let Ok(runtime) = runtime else {
            panic!("no runtime");
        };
        match runtime.block_on(walk(graph, &name(start), directions, depth, limits)) {
            Ok(walked) => walked,
            Err(error) => panic!("{error:?}"),
        }
    }

    /// The walk done the slow way: for each visible node, every visible node at the end of a path of at most
    /// `hidden` absent nodes, then a breadth first search over that relation.
    fn slow(
        graph: &Made,
        start: usize,
        directions: &[Direction],
        depth: usize,
        hidden: usize,
    ) -> Walked {
        let mut walked = Walked::default();
        walked.nodes.insert(name(start));
        for &direction in directions {
            let next = |node: &String| -> Vec<String> {
                graph
                    .edges
                    .iter()
                    .filter_map(|(a, b)| match direction {
                        Direction::Down => (a == node).then(|| b.clone()),
                        Direction::Up => (b == node).then(|| a.clone()),
                    })
                    .collect()
            };
            let mut reached = BTreeSet::from([name(start)]);
            let mut frontier = vec![name(start)];
            for _ in 0..depth {
                let mut after = BTreeSet::new();
                for from in &frontier {
                    let direct: BTreeSet<String> = next(from)
                        .into_iter()
                        .filter(|to| !graph.hidden.contains(to))
                        .collect();
                    let mut through = BTreeSet::new();
                    let mut visited = BTreeSet::new();
                    let mut last: Vec<String> = next(from)
                        .into_iter()
                        .filter(|to| graph.hidden.contains(to))
                        .collect();
                    visited.extend(last.iter().cloned());
                    for hop in 1..=hidden {
                        let mut further = Vec::new();
                        for node in &last {
                            for to in next(node) {
                                if !graph.hidden.contains(&to) {
                                    through.insert(to);
                                } else if hop < hidden && visited.insert(to.clone()) {
                                    further.push(to);
                                }
                            }
                        }
                        last = further;
                    }
                    let dashed = through.difference(&direct).map(|to| (to, true));
                    for (to, is_dashed) in direct.iter().map(|to| (to, false)).chain(dashed) {
                        walked.nodes.insert(to.clone());
                        if reached.insert(to.clone()) {
                            after.insert(to.clone());
                        }
                        let edge = match direction {
                            Direction::Down => (from.clone(), to.clone()),
                            Direction::Up => (to.clone(), from.clone()),
                        };
                        if is_dashed {
                            walked.dashed.insert(edge);
                        } else {
                            walked.edges.insert(edge);
                        }
                    }
                }
                frontier = after.into_iter().collect();
            }
        }
        walked.dashed.retain(|pair| !walked.edges.contains(pair));
        walked
    }

    const UNBOUNDED: Limits = Limits {
        hidden_per_edge: 3,
        max_nodes: 1_000,
        hidden_work: 100_000,
    };

    const BOTH: [Direction; 2] = [Direction::Up, Direction::Down];

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(512))]

        #[test]
        fn the_walk_equals_the_slow_one_and_names_nothing_hidden(
            edges in proptest::collection::vec((0_usize..9, 0_usize..9), 0..24),
            hidden in proptest::collection::vec(1_usize..9, 0..7),
            depth in 1_usize..5,
        ) {
            let mut graph = made(&edges, &hidden);
            let walked = run(&mut graph, 0, &BOTH, depth, UNBOUNDED);
            prop_assert_eq!(&walked, &slow(&graph, 0, &BOTH, depth, UNBOUNDED.hidden_per_edge));
            let named = walked
                .nodes
                .iter()
                .chain(walked.edges.iter().flat_map(|(a, b)| [a, b]))
                .chain(walked.dashed.iter().flat_map(|(a, b)| [a, b]));
            for node in named {
                prop_assert!(!graph.hidden.contains(node), "{node} is hidden");
            }
        }

        #[test]
        fn the_cap_counts_visible_nodes_only(
            edges in proptest::collection::vec((0_usize..9, 0_usize..9), 0..24),
            hidden in proptest::collection::vec(1_usize..9, 0..7),
            max_nodes in 1_usize..6,
        ) {
            let limits = Limits { max_nodes, ..UNBOUNDED };
            let mut graph = made(&edges, &hidden);
            let walked = run(&mut graph, 0, &[Direction::Down], 9, limits);
            let all = run(&mut graph, 0, &[Direction::Down], 9, UNBOUNDED);
            prop_assert!(walked.nodes.len() <= max_nodes);
            prop_assert_eq!(walked.truncated, all.nodes.len() > max_nodes);
        }
    }

    /// `0 -> 1 -> … -> length + 1`, all between absent.
    fn chain(length: usize) -> Made {
        let edges: Vec<(usize, usize)> = (0..=length).map(|n| (n, n + 1)).collect();
        let hidden: Vec<usize> = (1..=length).collect();
        made(&edges, &hidden)
    }

    #[test]
    fn a_hidden_chain_is_one_step_whatever_its_length_up_to_the_limit() {
        for length in [1, 2, 20] {
            let walked = run(&mut chain(length), 0, &[Direction::Down], 1, Limits::API);
            assert_eq!(walked.dashed, BTreeSet::from([(name(0), name(length + 1))]));
            assert!(walked.edges.is_empty() && !walked.truncated);
            assert_eq!(walked.nodes.len(), 2);
        }
        let walked = run(&mut chain(21), 0, &[Direction::Down], 10, Limits::API);
        assert_eq!(walked.nodes, BTreeSet::from([name(0)]));
        assert!(walked.dashed.is_empty() && !walked.truncated);
    }

    #[test]
    fn a_direct_edge_hides_no_dashed_twin() {
        let mut graph = made(&[(0, 2), (0, 1), (1, 2)], &[1]);
        let walked = run(&mut graph, 0, &[Direction::Down], 3, Limits::API);
        assert_eq!(walked.edges, BTreeSet::from([(name(0), name(2))]));
        assert!(walked.dashed.is_empty());
    }

    #[test]
    fn upwards_edges_are_written_source_first() {
        let mut graph = made(&[(1, 0), (2, 1)], &[]);
        let walked = run(&mut graph, 0, &[Direction::Up], 2, Limits::API);
        assert_eq!(
            walked.edges,
            BTreeSet::from([(name(1), name(0)), (name(2), name(1))])
        );
    }

    #[test]
    fn spent_hidden_work_keeps_direct_edges_and_says_nothing() {
        let limits = Limits {
            hidden_work: 0,
            ..Limits::API
        };
        let mut graph = made(&[(0, 1), (1, 2), (0, 3)], &[1]);
        let walked = run(&mut graph, 0, &[Direction::Down], 3, limits);
        assert_eq!(walked.nodes, BTreeSet::from([name(0), name(3)]));
        assert!(!walked.truncated);
    }

    #[test]
    fn work_spent_upstream_takes_nothing_from_downstream() {
        let limits = Limits {
            hidden_work: 1,
            ..Limits::API
        };
        // One dashed pair on each side of node 0.
        let mut graph = made(&[(2, 1), (1, 0), (0, 3), (3, 4)], &[1, 3]);
        let walked = run(&mut graph, 0, &BOTH, 1, limits);
        assert_eq!(
            walked.dashed,
            BTreeSet::from([(name(2), name(0)), (name(0), name(4))])
        );
    }
}
