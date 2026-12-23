//! A document kept in step with the Loro document that holds it.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use loro::{LoroMap, LoroValue, ValueOrContainer};
use serde_json::{Map, Value};
use vectorcraft_doc::{Document, Node};

use crate::link::{Error, Link};
use crate::order;
use crate::schema::{FIELD, MAPS, META, NODE, NOT_FIELDS, OWN_FIELDS, OWN_UNKNOWN, PLACE, SCHEMA, SCHEMA_KEY, in_lane, lane};
use crate::tree::{Flat, ROOT, bare};

type Fields = BTreeMap<String, String>;

/// What others changed: the keys of each map.
struct Delta<'a> {
    nodes: &'a BTreeSet<String>,
    places: &'a BTreeSet<String>,
    fields: &'a BTreeSet<String>,
}

pub struct Replica {
    link: Link,
    /// The document as the Loro document has it.
    synced: Arc<Document>,
}

impl std::fmt::Debug for Replica {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Replica").field("link", &self.link).finish_non_exhaustive()
    }
}

fn loro<T>(r: Result<T, impl std::fmt::Display>) -> Result<T, Error> {
    r.map_err(|e| Error::Loro(e.to_string()))
}

fn text(m: &LoroMap, key: &str) -> Option<String> {
    match m.get(key)? {
        ValueOrContainer::Value(LoroValue::String(s)) => Some(s.to_string()),
        _ => None,
    }
}

fn texts(m: &LoroMap) -> Vec<(String, String)> {
    let mut out = Vec::new();
    m.for_each(|k, v| {
        if let ValueOrContainer::Value(LoroValue::String(s)) = v {
            out.push((k.to_string(), s.to_string()));
        }
    });
    out
}

fn flat(d: &Document) -> Result<Flat, Error> {
    Flat::of(&d.layers).map_err(|id| Error::Loro(format!("two objects have the id {id}")))
}

fn record(n: &Node) -> Result<String, Error> {
    loro(serde_json::to_string(&bare(n)))
}

/// Moves `d`'s id counter past every id in use of the lane that starts at `first`.
fn free_ids(d: &mut Document, first: u64) {
    let mut next = if in_lane(first, d.peek_next_id()) { d.peek_next_id() } else { first };
    d.visit_stored(|n, _| {
        if in_lane(first, n.id.0) {
            next = next.max(n.id.0 + 1);
        }
    });
    d.set_next_id(next);
}

/// The document without its objects and its id counter.
fn frame(d: &Document) -> Document {
    let mut f = d.clone();
    f.layers.clear();
    f.set_next_id(1);
    f
}

/// Every shared part of the document but the tree.
fn fields(frame: &Document) -> Result<Fields, Error> {
    let Value::Object(all) = loro(serde_json::to_value(frame))? else { return Ok(Fields::new()) };
    let mut out = Fields::new();
    for (k, v) in all {
        if NOT_FIELDS.contains(&k.as_str()) || OWN_FIELDS.contains(&k.as_str()) {
            continue;
        }
        match v {
            Value::Object(entries) if MAPS.contains(&k.as_str()) => {
                for (e, v) in entries.into_iter().filter(|(e, _)| !OWN_UNKNOWN.contains(&e.as_str())) {
                    out.insert(format!("{k}/{e}"), v.to_string());
                }
            }
            v => {
                out.insert(k, v.to_string());
            }
        }
    }
    Ok(out)
}

/// A document of these fields, with no objects, and with what each person keeps from `own`.
fn from_fields(fields: &Fields, own: Option<&Document>, next_id: u64) -> Result<Document, Error> {
    let mut all = Map::new();
    let mut parts: BTreeMap<&str, Map<String, Value>> = BTreeMap::new();
    if let Some(Value::Object(mine)) = own.map(|d| loro(serde_json::to_value(frame(d)))).transpose()? {
        for (k, v) in mine {
            match v {
                v if OWN_FIELDS.contains(&k.as_str()) => {
                    all.insert(k, v);
                }
                Value::Object(entries) if k == "unknown" => {
                    parts.insert("unknown", entries.into_iter().filter(|(e, _)| OWN_UNKNOWN.contains(&e.as_str())).collect());
                }
                _ => {}
            }
        }
    }
    for (k, v) in fields {
        let v: Value = loro(serde_json::from_str(v))?;
        match k.split_once('/').and_then(|(map, e)| Some((*MAPS.iter().find(|m| **m == map)?, e))) {
            Some((map, e)) => {
                parts.entry(map).or_default().insert(e.into(), v);
            }
            None => {
                all.insert(k.clone(), v);
            }
        }
    }
    all.extend(parts.into_iter().map(|(k, v)| (k.to_string(), Value::Object(v))));
    all.insert("layers".into(), Value::Array(Vec::new()));
    all.insert("next_id".into(), next_id.into());
    loro(serde_json::from_value(Value::Object(all)))
}

fn check_schema(link: &Link) -> Result<(), Error> {
    match link.doc().get_map(META).get(SCHEMA_KEY) {
        Some(ValueOrContainer::Value(LoroValue::I64(n))) if n == i64::from(SCHEMA) => Ok(()),
        Some(ValueOrContainer::Value(LoroValue::I64(n))) => Err(Error::Schema(n)),
        _ => Err(Error::Schema(0)),
    }
}

impl Replica {
    /// Writes `d` into an empty room. The document must then take its new ids from this replica's
    /// lane ([`Replica::own_ids`]).
    pub fn seed(link: Link, d: &Arc<Document>) -> Result<Replica, Error> {
        if !link.version().is_empty() {
            return Err(Error::NotEmpty);
        }
        let new = flat(d)?;
        loro(link.doc().get_map(META).insert(SCHEMA_KEY, i64::from(SCHEMA)))?;
        let r = Replica { link, synced: d.clone() };
        r.write_tree(&Flat::default(), &new)?;
        r.write_fields(&Fields::new(), &fields(&frame(d))?)?;
        r.link.doc().commit();
        Ok(r)
    }

    /// Reads the room's document.
    pub fn join(link: Link) -> Result<(Replica, Arc<Document>), Error> {
        check_schema(&link)?;
        link.take_changed();
        let mut r = Replica { link, synced: Arc::new(Document::new(1.0, 1.0)) };
        let d = Arc::new(r.materialize()?);
        r.synced = d.clone();
        Ok((r, d))
    }

    pub fn link(&self) -> &Link {
        &self.link
    }

    pub fn synced(&self) -> &Arc<Document> {
        &self.synced
    }

    /// Makes `d` number its next objects from this replica's lane. An undo or a check of the
    /// whole document can leave the counter outside it.
    pub fn own_ids(&self, d: &mut Arc<Document>) {
        let first = lane(self.link.peer());
        if !in_lane(first, d.peek_next_id()) {
            free_ids(Arc::make_mut(d), first);
        }
    }

    /// Writes what `d` changed since the last flush or apply. Returns whether anything did.
    pub fn flush(&mut self, d: &Arc<Document>) -> Result<bool, Error> {
        if Arc::ptr_eq(d, &self.synced) {
            return Ok(false);
        }
        let mut wrote = false;
        if d.layers.len() != self.synced.layers.len() || d.layers.iter().zip(&self.synced.layers).any(|(a, b)| !Arc::ptr_eq(a, b)) {
            wrote |= self.write_tree(&flat(&self.synced)?, &flat(d)?)?;
        }
        let (old, new) = (frame(&self.synced), frame(d));
        if old != new {
            wrote |= self.write_fields(&fields(&old)?, &fields(&new)?)?;
        }
        self.link.doc().commit();
        self.synced = d.clone();
        Ok(wrote)
    }

    fn write_fields(&self, old: &Fields, new: &Fields) -> Result<bool, Error> {
        let map = self.link.doc().get_map(FIELD);
        let mut wrote = false;
        for (k, v) in new.iter().filter(|(k, v)| old.get(*k) != Some(v)) {
            loro(map.insert(k, v.as_str()))?;
            wrote = true;
        }
        for k in old.keys().filter(|k| !new.contains_key(*k)) {
            loro(map.delete(k))?;
            wrote = true;
        }
        Ok(wrote)
    }

    fn write_tree(&self, old: &Flat, new: &Flat) -> Result<bool, Error> {
        let (nodes, places) = (self.link.doc().get_map(NODE), self.link.doc().get_map(PLACE));
        let mut wrote = false;
        for (id, n) in &new.nodes {
            if old.nodes.get(id).is_some_and(|o| Arc::ptr_eq(o, n)) {
                continue;
            }
            let (key, text_now) = (id.to_string(), record(n)?);
            if text(&nodes, &key).as_deref() != Some(&text_now) {
                loro(nodes.insert(&key, text_now))?;
                wrote = true;
            }
        }
        for (parent, list) in &new.children {
            if old.list(*parent) == list.as_slice() {
                continue;
            }
            let now: HashMap<u64, String> = list
                .iter()
                .filter_map(|id| {
                    let at = text(&places, &id.to_string())?;
                    let (p, place) = at.split_once(' ')?;
                    (p == parent.to_string()).then(|| (*id, place.to_string()))
                })
                .collect();
            for (i, place) in order::assign(list, |id| now.get(id).map(String::as_str)) {
                if let Some(id) = list.get(i) {
                    loro(places.insert(&id.to_string(), format!("{parent} {place}")))?;
                    wrote = true;
                }
            }
        }
        for id in old.nodes.keys().filter(|id| !new.nodes.contains_key(id)) {
            loro(nodes.delete(&id.to_string()))?;
            loro(places.delete(&id.to_string()))?;
            wrote = true;
        }
        Ok(wrote)
    }

    /// The tree the Loro document holds. Objects not among `changed` are taken from `old`.
    fn read_tree(&self, old: &Flat, changed: &BTreeSet<String>) -> Flat {
        let mut out = Flat::default();
        let nodes = self.link.doc().get_map(NODE);
        nodes.for_each(|k, v| {
            let Ok(id) = k.parse::<u64>() else { return };
            if let Some(o) = old.nodes.get(&id).filter(|_| !changed.contains(k)) {
                out.nodes.insert(id, o.clone());
            } else if let ValueOrContainer::Value(LoroValue::String(s)) = v {
                // An object this version can't read is left out, never the whole document.
                if let Ok(n) = serde_json::from_str::<Node>(&s) {
                    out.nodes.insert(id, Arc::new(n));
                }
            }
        });
        let mut parents = HashMap::new();
        let mut at: Vec<(u64, String, u64)> = Vec::new();
        for (k, v) in texts(&self.link.doc().get_map(PLACE)) {
            if let (Ok(id), Some((p, place))) = (k.parse(), v.split_once(' '))
                && let Ok(p) = p.parse()
                && out.nodes.contains_key(&id)
            {
                parents.insert(id, p);
                at.push((p, place.into(), id));
            }
        }
        at.sort();
        for (p, _, id) in at {
            out.children.entry(p).or_default().push(id);
        }
        out.mend_loops(&parents);
        out
    }

    /// Takes in what others wrote: into `d` and every document of its history. Returns whether
    /// anything changed. A part this person changed and did not flush yet stays theirs, unless
    /// others changed that very part.
    pub fn apply<'a>(&mut self, d: &'a mut Arc<Document>, history: impl IntoIterator<Item = &'a mut Arc<Document>>) -> Result<bool, Error> {
        let changed = self.link.take_changed();
        if changed.values().all(BTreeSet::is_empty) {
            return Ok(false);
        }
        check_schema(&self.link)?;
        let none = BTreeSet::new();
        let of = |map: &str| changed.get(map).unwrap_or(&none);
        let delta = Delta { nodes: of(NODE), places: of(PLACE), fields: of(FIELD) };
        let old = self.synced.clone();
        let tree = self.read_tree(&flat(&old)?, delta.nodes);
        let shared: Fields = texts(&self.link.doc().get_map(FIELD)).into_iter().collect();
        let mut new = if delta.fields.is_empty() { old.as_ref().clone() } else { from_fields(&shared, Some(&old), old.peek_next_id())? };
        new.layers = tree.build(ROOT);
        let first = lane(self.link.peer());
        free_ids(&mut new, first);
        let new = Arc::new(new);
        self.synced = new.clone();

        // Steps share documents, so each is done once and they share the result.
        let mut done: HashMap<*const Document, Arc<Document>> = HashMap::from([(Arc::as_ptr(&old), new)]);
        let mut held = vec![old];
        for h in std::iter::once(d).chain(history) {
            let at = Arc::as_ptr(h);
            if let Some(n) = done.get(&at) {
                *h = n.clone();
                continue;
            }
            let mut now = rebase(h, &delta, &tree, &shared)?;
            // An object of this person's that someone else changed is now in the steps from before
            // it was drawn: going back to one must not give its id out again.
            free_ids(&mut now, first);
            let now = Arc::new(now);
            // Keeps the address from being used again while `done` knows it.
            held.push(std::mem::replace(h, now.clone()));
            done.insert(at, now);
        }
        Ok(true)
    }

    /// The Loro document's document read afresh, to check one kept in step against.
    pub fn materialize(&self) -> Result<Document, Error> {
        check_schema(&self.link)?;
        let shared: Fields = texts(&self.link.doc().get_map(FIELD)).into_iter().collect();
        let mut d = from_fields(&shared, None, lane(self.link.peer()))?;
        d.layers = self.read_tree(&Flat::default(), &BTreeSet::new()).build(ROOT);
        Ok(d)
    }
}

/// `d` with what others changed (`delta`) as the shared document has it (`tree`, `shared`).
fn rebase(d: &Document, delta: &Delta<'_>, tree: &Flat, shared: &Fields) -> Result<Document, Error> {
    let mut out = if delta.fields.is_empty() {
        d.clone()
    } else {
        let mut mine = fields(&frame(d))?;
        for k in delta.fields {
            match shared.get(k) {
                Some(v) => mine.insert(k.clone(), v.clone()),
                None => mine.remove(k),
            };
        }
        from_fields(&mine, Some(d), d.peek_next_id())?
    };
    if delta.nodes.is_empty() && delta.places.is_empty() {
        out.layers.clone_from(&d.layers);
        return Ok(out);
    }
    let mut mine = flat(d)?;
    let ids = |keys: &BTreeSet<String>| -> HashSet<u64> { keys.iter().filter_map(|k| k.parse().ok()).collect() };
    let (nodes, mut moved) = (ids(delta.nodes), ids(delta.places));
    for id in &nodes {
        match tree.nodes.get(id) {
            Some(n) => {
                if mine.nodes.insert(*id, Arc::new(bare(n))).is_none() {
                    moved.insert(*id);
                }
            }
            None => {
                mine.nodes.remove(id);
            }
        }
    }
    for list in mine.children.values_mut() {
        list.retain(|c| !moved.contains(c));
    }
    for (parent, list) in tree.children.iter().filter(|(_, l)| l.iter().any(|c| moved.contains(c))) {
        // Each goes after the sibling it follows, the ones before it being in place already.
        let mut after: Option<u64> = None;
        let into = mine.children.entry(*parent).or_default();
        for id in list {
            if moved.contains(id) {
                let i = after.and_then(|a| into.iter().position(|c| *c == a)).map_or(0, |i| i + 1);
                into.insert(i, *id);
            }
            if into.contains(id) {
                after = Some(*id);
            }
        }
    }
    out.layers = mine.build(ROOT);
    Ok(out)
}

/// Where two documents first differ in what a room holds; `None` when they hold the same.
pub fn difference(a: &Document, b: &Document) -> Option<String> {
    let (x, y) = match (fields(&frame(a)), fields(&frame(b))) {
        (Ok(x), Ok(y)) => (x, y),
        (Err(e), _) | (_, Err(e)) => return Some(e.to_string()),
    };
    if let Some(k) = x.keys().chain(y.keys()).find(|k| x.get(*k) != y.get(*k)) {
        return Some(format!("{k}: {:?} and {:?}", x.get(k), y.get(k)));
    }
    let (x, y) = match (flat(a), flat(b)) {
        (Ok(x), Ok(y)) => (x, y),
        (Err(e), _) | (_, Err(e)) => return Some(e.to_string()),
    };
    let mut todo = vec![ROOT];
    while let Some(p) = todo.pop() {
        if x.list(p) != y.list(p) {
            return Some(format!("in {p}: {:?} and {:?}", x.list(p), y.list(p)));
        }
        for id in x.list(p) {
            let (n, m) = (x.nodes.get(id).map(|n| record(n)), y.nodes.get(id).map(|n| record(n)));
            if n != m {
                return Some(format!("object {id}: {n:?} and {m:?}"));
            }
            todo.push(*id);
        }
    }
    None
}
