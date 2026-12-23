//! The document's tree of objects as flat lists, and back.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use vectorcraft_doc::Node;

/// The parent of the top-level layers. No object has this id.
pub(crate) const ROOT: u64 = 0;

/// Every object by id, and each parent's children in order. A node may still hold the children it
/// had: [`Flat::build`] goes by `children` alone, and keeps a node whole where the two agree.
#[derive(Default, Clone)]
pub(crate) struct Flat {
    pub nodes: HashMap<u64, Arc<Node>>,
    pub children: HashMap<u64, Vec<u64>>,
}

impl Flat {
    /// `Err` with an id that two objects have, or that no object may have.
    pub fn of(layers: &[Arc<Node>]) -> Result<Flat, u64> {
        let mut flat = Flat::default();
        let mut todo = vec![(ROOT, layers)];
        while let Some((parent, list)) = todo.pop() {
            for n in list {
                if n.id.0 == ROOT || flat.nodes.insert(n.id.0, n.clone()).is_some() {
                    return Err(n.id.0);
                }
                if let Some(c) = n.children().filter(|c| !c.is_empty()) {
                    todo.push((n.id.0, c));
                }
            }
            flat.children.insert(parent, list.iter().map(|n| n.id.0).collect());
        }
        Ok(flat)
    }

    pub fn list(&self, parent: u64) -> &[u64] {
        self.children.get(&parent).map(Vec::as_slice).unwrap_or_default()
    }

    /// The objects under `parent`. A branch that is as its node still has it is that very node.
    pub fn build(&self, parent: u64) -> Vec<Arc<Node>> {
        self.list(parent)
            .iter()
            .filter_map(|id| {
                let node = self.nodes.get(id)?;
                let Some(had) = node.children() else { return Some(node.clone()) };
                let now = self.build(*id);
                if had.len() == now.len() && had.iter().zip(&now).all(|(a, b)| Arc::ptr_eq(a, b)) {
                    return Some(node.clone());
                }
                let mut n = node.as_ref().clone();
                if let Some(c) = n.children_mut() {
                    *c = now;
                }
                Some(Arc::new(n))
            })
            .collect()
    }

    fn reachable(&self) -> HashSet<u64> {
        let mut seen = HashSet::new();
        let mut todo = vec![ROOT];
        while let Some(p) = todo.pop() {
            for id in self.list(p) {
                if self.nodes.contains_key(id) && seen.insert(*id) {
                    todo.push(*id);
                }
            }
        }
        seen
    }

    /// Two people who each put one group into the other's leave a loop that hangs from nothing.
    /// Its object with the lowest id goes on top of the bottom layer, on every replica alike.
    pub fn mend_loops(&mut self, parents: &HashMap<u64, u64>) {
        let mut reachable = self.reachable();
        let mut lost: Vec<u64> = self.nodes.keys().filter(|id| !reachable.contains(id)).copied().collect();
        lost.sort_unstable();
        for id in lost {
            if reachable.contains(&id) || !in_loop(id, parents) {
                continue;
            }
            let Some(layer) = self.list(ROOT).iter().find(|l| self.nodes.get(l).is_some_and(|n| n.children().is_some())).copied() else { return };
            if let Some(list) = parents.get(&id).and_then(|p| self.children.get_mut(p)) {
                list.retain(|c| *c != id);
            }
            self.children.entry(layer).or_default().push(id);
            reachable = self.reachable();
        }
    }
}

fn in_loop(id: u64, parents: &HashMap<u64, u64>) -> bool {
    let mut seen = HashSet::new();
    let mut at = id;
    while let Some(p) = parents.get(&at) {
        if *p == id {
            return true;
        }
        if !seen.insert(*p) {
            return false;
        }
        at = *p;
    }
    false
}

/// `node` without its children.
pub(crate) fn bare(node: &Node) -> Node {
    let mut n = node.clone();
    if let Some(c) = n.children_mut() {
        c.clear();
    }
    n
}
