use std::collections::BTreeMap;

use crate::{
    server::{Error, Result},
    stacks::{Frame, Stacks},
    wire::{Graph, Level},
};

#[derive(Default)]
struct Node {
    total: [i64; 2],
    own: [i64; 2],
    children: BTreeMap<String, Node>,
}

impl Node {
    fn add(&mut self, stacks: Stacks, side: usize) {
        for (frames, value) in stacks.values {
            let mut node = &mut *self;
            node.total[side] += value;
            for frame in frames {
                // Pyroscope's flame graph leaves out locations without a
                // symbol (its stack goes from the caller straight to the
                // callee); one still unsymbolized here is left out the same.
                let name = match frame.as_ref() {
                    Frame::Symbol { name, .. } => name.to_string(),
                    Frame::Address { .. } => continue,
                };
                node = node.children.entry(name).or_default();
                node.total[side] += value;
            }
            node.own[side] += value;
        }
    }

    fn scores(&self, scores: &mut Vec<i64>) {
        for child in self.children.values() {
            scores.push(child.score());
            child.scores(scores);
        }
    }

    fn score(&self) -> i64 {
        self.total[0].max(self.total[1])
    }
}

pub fn flamegraph(left: Stacks, right: Option<Stacks>, max_nodes: usize) -> Result<Graph> {
    let diff = right.is_some();
    let mut root = Node::default();
    root.add(left, 0);
    if let Some(right) = right {
        root.add(right, 1);
    }
    let mut scores = Vec::new();
    root.scores(&mut scores);
    let cutoff = if scores.len() > max_nodes {
        *scores
            .select_nth_unstable_by(max_nodes - 1, |a, b| b.cmp(a))
            .1
    } else {
        0
    };
    let mut output = Output {
        graph: Graph {
            total: root.total[0]
                .checked_add(root.total[1])
                .ok_or(Error::limit("combined profile sample sum overflow"))?,
            left_ticks: if diff { root.total[0] } else { 0 },
            right_ticks: root.total[1],
            ..Default::default()
        },
        names: BTreeMap::new(),
        previous_ends: Vec::new(),
        cutoff,
        diff,
    };
    output.emit("total", &root, 0, [0; 2]);
    Ok(output.graph)
}

struct Output {
    graph: Graph,
    names: BTreeMap<String, i64>,
    previous_ends: Vec<[i64; 2]>,
    cutoff: i64,
    diff: bool,
}

impl Output {
    fn emit(&mut self, name: &str, node: &Node, depth: usize, offset: [i64; 2]) {
        let index = *self.names.entry(name.into()).or_insert_with(|| {
            let index = self.graph.names.len() as i64;
            self.graph.names.push(name.into());
            index
        });
        if depth == self.graph.levels.len() {
            self.graph.levels.push(Level::default());
            self.previous_ends.push([0; 2]);
        }
        let values = &mut self.graph.levels[depth].values;
        values.extend([
            offset[0] - self.previous_ends[depth][0],
            node.total[0],
            node.own[0],
        ]);
        if self.diff {
            values.extend([
                offset[1] - self.previous_ends[depth][1],
                node.total[1],
                node.own[1],
            ]);
        }
        values.push(index);
        self.previous_ends[depth] = [offset[0] + node.total[0], offset[1] + node.total[1]];
        self.graph.max_self = self.graph.max_self.max(node.own[0]).max(node.own[1]);
        let mut cursor = [offset[0] + node.own[0], offset[1] + node.own[1]];
        let mut other = Node::default();
        for (name, child) in &node.children {
            if child.score() >= self.cutoff && name != "other" {
                self.emit(name, child, depth + 1, cursor);
                cursor[0] += child.total[0];
                cursor[1] += child.total[1];
            } else {
                other.total[0] += child.total[0];
                other.total[1] += child.total[1];
            }
        }
        if other.score() > 0 {
            other.own = other.total;
            self.emit("other", &other, depth + 1, cursor);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    fn symbol(name: &str) -> Arc<Frame> {
        Arc::new(Frame::Symbol {
            name: name.into(),
            system_name: name.into(),
            file: "".into(),
            line: 0,
            column: 0,
        })
    }

    #[test]
    fn unsymbolized_frames_are_left_out_as_pyroscope_does() {
        let address = Arc::new(Frame::Address {
            module: "libc.so.6".into(),
            build_id: "".into(),
            address: "0x891f4".into(),
            relative: true,
        });
        let mut stacks = Stacks::default();
        stacks
            .add_stack(&vec![symbol("clone"), address.clone(), symbol("run")], 3)
            .unwrap();
        stacks
            .add_stack(&vec![symbol("clone"), symbol("run")], 2)
            .unwrap();
        stacks.add_stack(&vec![address], 1).unwrap();
        let graph = flamegraph(stacks, None, 16).unwrap();
        assert_eq!(graph.names, ["total", "clone", "run"]);
        assert_eq!(graph.total, 6);
        // The address-only sample stays in the total as the root's own value.
        assert_eq!(&graph.levels[0].values, &[0, 6, 1, 0]);
        assert_eq!(&graph.levels[2].values, &[1, 5, 5, 2]);
    }
}
