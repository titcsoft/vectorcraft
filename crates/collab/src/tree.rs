//! The document's tree of objects as flat lists, and back.

use std::borrow::Cow;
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

    /// Adds the objects under `id`, and `id`, to `seen`.
    fn reach(&self, id: u64, seen: &mut HashSet<u64>) {
        let mut todo = vec![id];
        while let Some(p) = todo.pop() {
            if seen.insert(p) {
                todo.extend(self.list(p).iter().filter(|c| self.nodes.contains_key(c)));
            }
        }
    }

    fn holds(&self, id: u64) -> bool {
        id == ROOT || self.nodes.get(&id).is_some_and(|n| n.children().is_some())
    }

    /// The bottom layer, where an object goes that has no place left.
    fn bottom_layer(&self) -> Option<u64> {
        self.list(ROOT).iter().find(|l| self.holds(**l)).copied()
    }

    /// Lists the objects under their parents by `places`, which also keeps the places of deleted
    /// objects. An object whose parent someone deleted at the same moment goes where that parent
    /// was, in the nearest group or layer that is left, on every replica alike.
    pub fn place(&mut self, places: &HashMap<u64, (u64, String)>) {
        let mut parents = HashMap::new();
        let mut at: Vec<(u64, &str, u64)> = Vec::new();
        let mut homeless = Vec::new();
        let mut gone = HashMap::new();
        for id in self.nodes.keys() {
            let Some((under, place)) = places.get(id) else { continue };
            let (parent, place) = if self.holds(*under) { (*under, place.as_str()) } else { self.left_of(*under, places, &mut gone) };
            if parent == ROOT && !self.nodes.get(id).is_some_and(|n| n.is_layer()) && *under != ROOT {
                homeless.push(*id);
                continue;
            }
            parents.insert(*id, parent);
            at.push((parent, place, *id));
        }
        at.sort_unstable();
        for (p, _, id) in at {
            self.children.entry(p).or_default().push(id);
        }
        homeless.sort_unstable();
        if let Some(layer) = self.bottom_layer() {
            for id in homeless {
                parents.insert(id, layer);
                self.children.entry(layer).or_default().push(id);
            }
        }
        self.mend_loops(&parents);
        self.cut_below(MAX_DEPTH);
    }

    /// The nearest object above the deleted `id` that is left, and the place there of what was
    /// deleted under it. `gone` keeps the answers, so that a long chain is walked once.
    fn left_of<'a>(&self, id: u64, places: &'a HashMap<u64, (u64, String)>, gone: &mut HashMap<u64, (u64, &'a str)>) -> (u64, &'a str) {
        let mut walked = Vec::new();
        let mut at = id;
        let left = loop {
            if let Some(known) = gone.get(&at) {
                break *known;
            }
            // Until the walk ends, what it passes counts as having nothing left above it: a loop.
            gone.insert(at, (ROOT, ""));
            walked.push(at);
            match places.get(&at) {
                Some((up, place)) if self.holds(*up) => break (*up, place.as_str()),
                Some((up, _)) => at = *up,
                None => break (ROOT, ""),
            }
        };
        gone.extend(walked.into_iter().map(|id| (id, left)));
        left
    }

    /// Whether what holds others changed from `was` to this: a group or layer that came, went or
    /// moved, or an object that began or ceased to hold others. The places of others can then mean
    /// something else, though nobody wrote them.
    pub fn holders_changed(&self, was: &Flat) -> bool {
        let moved = |a: &Flat, b: &Flat| {
            a.children.iter().any(|(parent, list)| {
                let other = b.list(*parent);
                list.as_slice() != other
                    && (*parent == ROOT || {
                        let other: HashSet<&u64> = other.iter().collect();
                        list.iter().any(|id| a.holds(*id) && !other.contains(id))
                    })
            })
        };
        moved(self, was)
            || moved(was, self)
            || self
                .nodes
                .iter()
                .any(|(id, n)| was.nodes.get(id).is_some_and(|o| !Arc::ptr_eq(o, n) && o.children().is_some() != n.children().is_some()))
    }

    /// Whether the same objects are in the same places.
    pub fn same_places(&self, other: &Flat) -> bool {
        let mut todo = vec![ROOT];
        while let Some(parent) = todo.pop() {
            if self.list(parent) != other.list(parent) {
                return false;
            }
            todo.extend(self.list(parent));
        }
        true
    }

    /// Two people who each put one group into the other's leave a loop that hangs from nothing.
    /// Its object with the lowest id goes on top of the bottom layer, on every replica alike.
    fn mend_loops(&mut self, parents: &HashMap<u64, u64>) {
        let mut reachable = HashSet::new();
        self.reach(ROOT, &mut reachable);
        let mut lost: Vec<u64> = parents.keys().filter(|id| !reachable.contains(id)).copied().collect();
        lost.sort_unstable();
        let loops = in_loops(&lost, parents);
        for id in lost {
            if reachable.contains(&id) || !loops.contains(&id) {
                continue;
            }
            let Some(layer) = self.bottom_layer() else { return };
            if let Some(list) = parents.get(&id).and_then(|p| self.children.get_mut(p)) {
                list.retain(|c| *c != id);
            }
            self.children.entry(layer).or_default().push(id);
            self.reach(id, &mut reachable);
        }
    }

    /// Leaves out what is nested deeper than `depth`: walking it would overflow the stack.
    fn cut_below(&mut self, depth: usize) {
        let mut level = vec![ROOT];
        for _ in 0..depth {
            level = level.iter().flat_map(|p| self.list(*p)).copied().collect();
            if level.is_empty() {
                return;
            }
        }
        for id in level {
            self.children.remove(&id);
        }
    }

    /// Where each object is: its parent and its index there.
    pub fn index(&self) -> HashMap<u64, (u64, usize)> {
        self.children.iter().flat_map(|(p, list)| list.iter().enumerate().map(|(i, id)| (*id, (*p, i)))).collect()
    }
}

/// How deep groups may nest in a room.
const MAX_DEPTH: usize = 256;

/// Those of `ids`, and of what is above them, that are in a loop of parents.
fn in_loops(ids: &[u64], parents: &HashMap<u64, u64>) -> HashSet<u64> {
    let mut loops = HashSet::new();
    let mut seen = HashSet::new();
    for id in ids {
        let mut walked = Vec::new();
        let mut at = *id;
        while seen.insert(at) {
            walked.push(at);
            match parents.get(&at) {
                Some(p) => at = *p,
                None => break,
            }
        }
        // The walk came back to something it passed itself: from there on it is a loop.
        if let Some(start) = walked.iter().position(|w| *w == at).filter(|_| parents.contains_key(&at)) {
            loops.extend(walked.drain(start..));
        }
    }
    loops
}

/// `node` without its children.
pub(crate) fn bare(node: &Node) -> Node {
    let mut n = node.clone();
    if let Some(c) = n.children_mut() {
        c.clear();
    }
    n
}

/// An earlier document of this person's (an undo step) with what others changed since: `nodes` and
/// `places` are the objects whose content and place they wrote, `tree` is the shared document and
/// `at` its [`Flat::index`].
///
/// A step can lack the group an object now is in, because this person made the group later. The
/// object then stays where the step has it, or goes where the group is: a step never lacks an
/// object of another person's, or going back to it would delete that object for everyone.
pub(crate) fn rebase(
    layers: &[Arc<Node>],
    nodes: &HashSet<u64>,
    places: &HashSet<u64>,
    tree: &Flat,
    at: &HashMap<u64, (u64, usize)>,
) -> Vec<Arc<Node>> {
    let mut step = Step::default();
    step.lists.insert(ROOT, Cow::Borrowed(layers));
    let mut todo = vec![(ROOT, layers)];
    while let Some((parent, list)) = todo.pop() {
        for n in list {
            let id = n.id.0;
            if nodes.contains(&id) || places.contains(&id) {
                step.held.insert(id, (n.clone(), parent));
            }
            if let Some(c) = n.children() {
                step.up.insert(id, parent);
                step.lists.insert(id, Cow::Borrowed(c.as_slice()));
                todo.push((id, c));
            }
        }
    }
    let mut out: HashSet<u64> = HashSet::new();
    let mut moved: HashSet<u64> = places.iter().filter(|id| tree.nodes.contains_key(id)).copied().collect();
    for id in nodes {
        let now = tree.nodes.get(id);
        if now.is_none_or(|n| n.children().is_none())
            && let Some(list) = step.lists.remove(id)
        {
            for c in list.iter() {
                moved.insert(c.id.0);
                step.held.entry(c.id.0).or_insert((c.clone(), *id));
            }
        }
        match now {
            Some(n) => {
                if n.children().is_some() {
                    step.lists.entry(*id).or_default();
                }
                match step.held.get_mut(id) {
                    Some(held) => held.0 = n.clone(),
                    None => {
                        step.held.insert(*id, (n.clone(), GONE));
                        moved.insert(*id);
                    }
                }
            }
            None => {
                out.insert(*id);
            }
        }
    }
    moved.retain(|id| !out.contains(id) && step.held.contains_key(id));

    // By depth in the shared tree, so that a group is in its place before what is in it.
    let mut order: Vec<(usize, u64)> = moved.iter().map(|id| (depth(*id, at), *id)).collect();
    order.sort_unstable();
    let mut into: HashMap<u64, Vec<u64>> = HashMap::new();
    for (_, id) in order {
        let was = step.held.get(&id).map_or(GONE, |h| h.1);
        let want = at.get(&id).map(|(p, _)| *p);
        let stays = step.lists.contains_key(&was);
        let to = match want {
            Some(p) if step.lists.contains_key(&p) && !step.under(p, id) => p,
            _ if stays => {
                moved.remove(&id);
                continue;
            }
            Some(p) => step.nearest(p, |x| at.get(&x).map(|(p, _)| *p)),
            None => step.nearest(was, |x| step.up.get(&x).copied()),
        };
        let layer = step.held.get(&id).is_some_and(|h| h.0.is_layer());
        let to =
            if (to == ROOT && !layer && want != Some(ROOT)) || step.under(to, id) { step.bottom_layer(&out, &moved).unwrap_or(ROOT) } else { to };
        if step.lists.contains_key(&id) {
            step.up.insert(id, to);
        }
        into.entry(to).or_default().push(id);
    }
    // Only the lists that change are copied: a step can hold a great many objects.
    let mut changed: HashSet<u64> = step.held.values().map(|(_, was)| *was).collect();
    for id in &changed {
        let Some(list) = step.lists.get_mut(id).map(Cow::to_mut) else { continue };
        list.retain(|c| !moved.contains(&c.id.0) && !out.contains(&c.id.0));
        for c in list.iter_mut().filter(|c| nodes.contains(&c.id.0)) {
            if let Some((now, _)) = step.held.get(&c.id.0) {
                *c = now.clone();
            }
        }
    }
    for (parent, mut ids) in into {
        let Some(list) = step.lists.get_mut(&parent).map(Cow::to_mut) else { continue };
        changed.insert(parent);
        ids.sort_unstable_by_key(|id| at.get(id).filter(|(p, _)| *p == parent).map_or((1, 0, *id), |(_, i)| (0, *i, *id)));
        // Each goes after the sibling it follows in the shared tree.
        let have: HashSet<u64> = list.iter().map(|c| c.id.0).collect();
        let siblings = tree.list(parent);
        let mut after: HashMap<u64, Vec<Arc<Node>>> = HashMap::new();
        let mut last = Vec::new();
        for id in ids {
            let Some((node, _)) = step.held.get(&id) else { continue };
            match at.get(&id).filter(|(p, _)| *p == parent) {
                Some((_, i)) => {
                    let before = siblings.get(..*i).and_then(|s| s.iter().rev().find(|s| have.contains(s))).copied();
                    after.entry(before.unwrap_or(GONE)).or_default().push(node.clone());
                }
                None => last.push(node.clone()),
            }
        }
        let mut new = after.remove(&GONE).unwrap_or_default();
        for c in list.drain(..) {
            let id = c.id.0;
            new.push(c);
            new.extend(after.remove(&id).unwrap_or_default());
        }
        new.extend(last);
        *list = new;
    }
    changed.extend(nodes);
    let mut dirty: HashSet<u64> = HashSet::new();
    for id in changed {
        let mut at = Some(id);
        while let Some(id) = at.filter(|id| dirty.insert(*id)) {
            at = step.up.get(&id).copied();
        }
    }
    step.build(ROOT, &dirty)
}

/// No object: ids end far below it.
const GONE: u64 = u64::MAX;

fn depth(id: u64, at: &HashMap<u64, (u64, usize)>) -> usize {
    let mut at_id = id;
    (0..MAX_DEPTH)
        .find(|_| match at.get(&at_id) {
            Some((p, _)) => {
                at_id = *p;
                false
            }
            None => true,
        })
        .unwrap_or(MAX_DEPTH)
}

/// An earlier document, its lists of objects apart from each other.
#[derive(Default)]
struct Step<'a> {
    lists: HashMap<u64, Cow<'a, [Arc<Node>]>>,
    /// The parent of each object that can hold others.
    up: HashMap<u64, u64>,
    /// The objects others changed, and the parent the step has each in.
    held: HashMap<u64, (Arc<Node>, u64)>,
}

impl Step<'_> {
    /// Whether `id` is `under` or inside it.
    fn under(&self, id: u64, under: u64) -> bool {
        let mut at = id;
        for _ in 0..=self.up.len() {
            if at == under {
                return true;
            }
            match self.up.get(&at) {
                Some(p) => at = *p,
                None => return false,
            }
        }
        false
    }

    /// `id`, or the nearest above it that the step has.
    fn nearest(&self, id: u64, up: impl Fn(u64) -> Option<u64>) -> u64 {
        let mut at = id;
        for _ in 0..=MAX_DEPTH {
            if self.lists.contains_key(&at) {
                return at;
            }
            match up(at) {
                Some(p) => at = p,
                None => return ROOT,
            }
        }
        ROOT
    }

    fn bottom_layer(&self, out: &HashSet<u64>, moved: &HashSet<u64>) -> Option<u64> {
        let top = self.lists.get(&ROOT)?;
        top.iter().map(|n| n.id.0).find(|id| self.lists.contains_key(id) && !out.contains(id) && !moved.contains(id))
    }

    /// The objects under `parent`. Those not in `dirty` are as their nodes have them.
    fn build(&self, parent: u64, dirty: &HashSet<u64>) -> Vec<Arc<Node>> {
        let list = self.lists.get(&parent).map(Cow::as_ref).unwrap_or_default();
        list.iter()
            .map(|node| {
                let Some(had) = node.children().filter(|_| dirty.contains(&node.id.0)) else { return node.clone() };
                let now = self.build(node.id.0, dirty);
                if had.len() == now.len() && had.iter().zip(&now).all(|(a, b)| Arc::ptr_eq(a, b)) {
                    return node.clone();
                }
                let mut n = node.as_ref().clone();
                if let Some(c) = n.children_mut() {
                    *c = now;
                }
                Arc::new(n)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use vectorcraft_doc::{LayerColor, NodeId};

    use super::*;

    const LAYER: u64 = 1;

    fn placed(groups: impl IntoIterator<Item = u64>, places: impl IntoIterator<Item = (u64, u64)>) -> Flat {
        let mut flat = Flat::default();
        flat.nodes.insert(LAYER, Arc::new(Node::layer(NodeId(LAYER), "Layer 1", LayerColor::Preset(0))));
        flat.nodes.extend(groups.into_iter().map(|id| (id, Arc::new(Node::group(NodeId(id), Vec::new())))));
        let places = places.into_iter().chain([(LAYER, ROOT)]).map(|(id, parent)| (id, (parent, "a".to_string())));
        flat.place(&places.collect());
        flat
    }

    /// Going up from each object afresh takes hours for this many.
    const MANY: u64 = 200_000;

    #[test]
    fn many_objects_under_a_long_chain_of_deleted_groups_go_where_the_chain_was() {
        let (chain, objects) = (10..10 + MANY, 1_000_000..1_000_000 + MANY);
        let end = chain.end - 1;
        let places = chain.map(|id| (id, if id == 10 { LAYER } else { id - 1 })).chain(objects.clone().map(|id| (id, end)));
        let flat = placed(objects.clone(), places);
        assert_eq!(flat.list(LAYER), objects.collect::<Vec<_>>());
    }

    #[test]
    fn deleted_groups_in_a_loop_leave_their_objects_to_the_bottom_layer() {
        let flat = placed([50, 51], [(10, 11), (11, 10), (12, 10), (50, 12), (51, 11)]);
        assert_eq!(flat.list(LAYER), [50, 51]);
    }

    #[test]
    fn a_loop_with_a_long_tail_hangs_from_its_lowest_id() {
        let last = 10 + MANY;
        // Each group is in the next one, and the last two are in each other.
        let flat = placed(10..=last, (10..last).map(|id| (id, id + 1)).chain([(last, last - 1)]));
        assert_eq!(flat.list(LAYER), [last - 1]);
        assert_eq!(flat.list(last - 1), [last - 2, last]);
        assert_eq!(flat.list(last), [0; 0]);
    }
}
