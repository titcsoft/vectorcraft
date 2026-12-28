//! A document kept in step with the Loro document that holds it.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use loro::{LoroMap, LoroValue, ValueOrContainer};
use serde_json::{Map, Value};
use vectorcraft_doc::{Document, Node};

use crate::link::{Error, Link};
use crate::media::{Media, lost_its_bytes};
use crate::order;
use crate::parts;
use crate::schema::{
    ARTBOARDS, FIELD, IMAGES, META, NODE, NOT_FIELDS, OWN_FIELDS, OWN_UNKNOWN, PLACE, REQUIRED, SCHEMA, SCHEMA_KEY, UNKNOWN, in_lane, lane,
};
use crate::tree::{Flat, ROOT, bare, rebase};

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
    /// The last flush put objects of others elsewhere than `synced` has them. The next apply takes
    /// that in.
    behind: bool,
    /// Pictures the last flush found gone from this person's document. The room keeps them, and the
    /// next apply puts them back: someone else may have used one since.
    dropped: BTreeSet<String>,
    /// The next id of this replica's lane that no flushed document has given out.
    next_id: u64,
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

fn is_image(field: &str) -> bool {
    field.strip_prefix(IMAGES).is_some_and(|rest| rest.starts_with('/'))
}

/// Every shared part of the document but the tree, by the key of its entry ([`parts`]).
fn fields(frame: &Document, media: &mut Media) -> Result<Fields, Error> {
    let Value::Object(all) = loro(serde_json::to_value(frame))? else { return Ok(Fields::new()) };
    let mut out = Fields::new();
    for (k, v) in all {
        if NOT_FIELDS.contains(&k.as_str()) || OWN_FIELDS.contains(&k.as_str()) {
            continue;
        }
        match v {
            Value::Object(entries) if k == IMAGES => {
                for (e, mut v) in entries {
                    if let (Some(entry), Some(blob)) = (v.as_object_mut(), frame.images.get(&e)) {
                        media.name(entry, blob);
                    }
                    out.insert(format!("{k}/{e}"), v.to_string());
                }
            }
            Value::Object(mut entries) if k == UNKNOWN => {
                entries.retain(|e, _| !OWN_UNKNOWN.contains(&e.as_str()));
                parts::split(&k, Value::Object(entries), &mut out);
            }
            v => parts::split(&k, v, &mut out),
        }
    }
    Ok(out)
}

/// A document of these fields, with no objects, and with what each person keeps from `own`.
fn from_fields(fields: &Fields, own: Option<&Document>, next_id: u64, media: &mut Media) -> Result<Document, Error> {
    let mut d = without_bytes(fields, own, next_id)?;
    if let Some(own) = own {
        // Not saved, but the copies of a document carry them.
        d.link_given = own.link_given.clone();
        d.retired_artboard_id = own.retired_artboard_id.clone();
        d.unresolved_fonts = own.unresolved_fonts.clone();
        d.mask_edit = own.mask_edit;
        d.symbol_edit = own.symbol_edit.clone();
    }
    for (key, blob) in &mut d.images {
        if let Some(entry) = fields.get(&format!("{IMAGES}/{key}")) {
            media.give(blob, &loro(serde_json::from_str(entry))?);
        }
    }
    Ok(d)
}

/// The same with no bytes in its pictures.
fn without_bytes(fields: &Fields, own: Option<&Document>, next_id: u64) -> Result<Document, Error> {
    let mut all = Map::new();
    let (mut images, mut own_unknown, mut others) = (Map::new(), Map::new(), Vec::new());
    if let Some(Value::Object(mine)) = own.map(|d| loro(serde_json::to_value(frame(d)))).transpose()? {
        for (k, v) in mine {
            match v {
                v if OWN_FIELDS.contains(&k.as_str()) => {
                    all.insert(k, v);
                }
                Value::Object(entries) if k == UNKNOWN => {
                    own_unknown = entries.into_iter().filter(|(e, _)| OWN_UNKNOWN.contains(&e.as_str())).collect();
                }
                _ => {}
            }
        }
    }
    for (k, v) in fields {
        let v: Value = loro(serde_json::from_str(v))?;
        match k.split_once('/') {
            Some((IMAGES, e)) => drop(images.insert(e.into(), v)),
            _ => others.push((k.clone(), v)),
        }
    }
    all.extend(parts::join(others));
    all.insert(IMAGES.into(), Value::Object(images));
    if let Some(unknown) = all.entry(UNKNOWN).or_insert_with(|| Value::Object(Map::new())).as_object_mut() {
        unknown.retain(|e, _| !OWN_UNKNOWN.contains(&e.as_str()));
        unknown.extend(own_unknown);
    }
    // Each of two people can delete the artboard the other one keeps.
    if all.get(ARTBOARDS).is_some_and(|a| a.as_array().is_some_and(Vec::is_empty)) {
        all.remove(ARTBOARDS);
    }
    if REQUIRED.iter().any(|k| !all.contains_key(*k)) {
        let Value::Object(new) = loro(serde_json::to_value(Document::new(612.0, 792.0)))? else {
            return Err(Error::Loro("a document is an object".into()));
        };
        for (k, v) in new.into_iter().filter(|(k, _)| REQUIRED.contains(&k.as_str())) {
            all.entry(k).or_insert(v);
        }
    }
    all.insert("layers".into(), Value::Array(Vec::new()));
    all.insert("next_id".into(), next_id.into());
    loro(serde_json::from_value(Value::Object(all)))
}

/// The fields that read. One that does not (written by a newer build, or damaged) is left out as if
/// nobody had set it, so that it never keeps people out of the room.
fn readable(fields: Fields) -> Fields {
    let Err(e) = without_bytes(&fields, None, 1) else { return fields };
    let mut keys: Vec<&String> = fields.keys().collect();
    let half = keys.split_off(keys.len() / 2).first().map(|k| k.to_string());
    let Some(half) = half.filter(|_| fields.len() > 1) else {
        log::warn!("co-editing passes over {:?}: {e}", fields.keys().next());
        return Fields::new();
    };
    let mut first = fields;
    let second = first.split_off(&half);
    let mut all = readable(first);
    all.extend(readable(second));
    all
}

/// An object's id as the room writes it. Another spelling of the same number is no id.
fn id_of(key: &str) -> Option<u64> {
    key.parse().ok().filter(|id: &u64| *id != ROOT && id.to_string() == key)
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
        let r = Replica { link, synced: d.clone(), behind: false, dropped: BTreeSet::new(), next_id: 0 };
        r.write_tree(&Flat::default(), &new)?;
        let all = fields(&frame(d), &mut r.link.media())?;
        r.write_fields(&Fields::new(), &all)?;
        r.link.doc().commit();
        Ok(r)
    }

    /// Reads the room's document.
    pub fn join(link: Link) -> Result<(Replica, Arc<Document>), Error> {
        check_schema(&link)?;
        link.take_changed();
        let mut r = Replica { link, synced: Arc::new(Document::new(1.0, 1.0)), behind: false, dropped: BTreeSet::new(), next_id: 0 };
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

    /// Makes `d` number its next objects from this replica's lane, with ids no object of the room
    /// has had. A check of the whole document can leave the counter outside the lane, and an undo
    /// takes it back: but others can still have put something into the group that is undone, and
    /// that would go into the object that got the group's id.
    pub fn own_ids(&self, d: &mut Arc<Document>) {
        let first = lane(self.link.peer());
        if !in_lane(first, d.peek_next_id()) {
            free_ids(Arc::make_mut(d), first);
        }
        if d.peek_next_id() < self.next_id {
            Arc::make_mut(d).raise_next_id(self.next_id);
        }
    }

    /// Writes what `d` changed since the last flush or apply. Returns whether anything did. An
    /// [`Replica::apply`] must follow: a group that `d` brings back or moves can take along what
    /// others put into it.
    pub fn flush(&mut self, d: &Arc<Document>) -> Result<bool, Error> {
        if Arc::ptr_eq(d, &self.synced) {
            return Ok(false);
        }
        if in_lane(lane(self.link.peer()), d.peek_next_id()) {
            self.next_id = self.next_id.max(d.peek_next_id());
        }
        let mut wrote = false;
        if d.layers.len() != self.synced.layers.len() || d.layers.iter().zip(&self.synced.layers).any(|(a, b)| !Arc::ptr_eq(a, b)) {
            let (old, new) = (flat(&self.synced)?, flat(d)?);
            wrote |= self.write_tree(&old, &new)?;
            self.behind |= new.holders_changed(&old) && !self.read_tree(&new, &BTreeSet::new()).same_places(&new);
        }
        let (old, new) = (frame(&self.synced), frame(d));
        if old != new {
            let (old, new) = {
                let mut media = self.link.media();
                media.look(d);
                (fields(&old, &mut media)?, fields(&new, &mut media)?)
            };
            wrote |= self.write_fields(&old, &new)?;
            self.dropped.extend(old.into_keys().filter(|k| is_image(k) && !new.contains_key(k)));
        }
        self.link.doc().commit();
        self.synced = d.clone();
        Ok(wrote)
    }

    fn write_fields(&self, old: &Fields, new: &Fields) -> Result<bool, Error> {
        let map = self.link.doc().get_map(FIELD);
        let mut wrote = false;
        // Others deleted every artboard there was: this person's document still has some, and keeps them.
        let bare = !self.has_an_artboard(new);
        let stays = |k: &str| bare && k.starts_with(ARTBOARDS);
        for (k, v) in new.iter().filter(|(k, v)| old.get(*k) != Some(v) || stays(k)) {
            if is_image(k) {
                if old.get(k).is_some_and(|old| lost_its_bytes(old, v)) {
                    continue;
                }
                self.link.media().share(v);
            }
            loro(map.insert(k, v.as_str()))?;
            wrote = true;
        }
        for k in old.keys().filter(|k| !new.contains_key(*k) && !is_image(k)) {
            loro(map.delete(k))?;
            wrote = true;
        }
        Ok(wrote)
    }

    /// Whether the room has an artboard, one of `fields` or another.
    fn has_an_artboard(&self, fields: &Fields) -> bool {
        let map = self.link.doc().get_map(FIELD);
        let is_one = |k: &str| k.strip_prefix(ARTBOARDS).is_some_and(|rest| rest.starts_with('/'));
        fields.keys().any(|k| is_one(k) && map.get(k).is_some()) || map.keys().any(|k| is_one(k.as_str()))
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
            // Its place stays: someone may be putting an object into it right now, which then goes
            // where it was.
            wrote = true;
        }
        Ok(wrote)
    }

    /// The tree the Loro document holds. Objects not among `changed` are taken from `old`.
    fn read_tree(&self, old: &Flat, changed: &BTreeSet<String>) -> Flat {
        let mut out = Flat::default();
        let nodes = self.link.doc().get_map(NODE);
        nodes.for_each(|k, v| {
            let Some(id) = id_of(k) else { return };
            if let Some(o) = old.nodes.get(&id).filter(|_| !changed.contains(k)) {
                out.nodes.insert(id, o.clone());
            } else if let ValueOrContainer::Value(LoroValue::String(s)) = v {
                // An object this version can't read, or that says it is another, is left out, never
                // the whole document.
                if let Ok(n) = serde_json::from_str::<Node>(&s)
                    && n.id.0 == id
                {
                    out.nodes.insert(id, Arc::new(bare(&n)));
                }
            }
        });
        let places = texts(&self.link.doc().get_map(PLACE)).into_iter().filter_map(|(k, v)| {
            let (p, place) = v.split_once(' ')?;
            Some((id_of(&k)?, (p.parse().ok()?, place.to_string())))
        });
        out.place(&places.collect());
        out
    }

    fn shared_fields(&self) -> Fields {
        readable(texts(&self.link.doc().get_map(FIELD)).into_iter().collect())
    }

    /// Takes in what others wrote: into `d` and every document of its history. Returns whether
    /// anything changed. A part this person changed and did not flush yet stays theirs, unless
    /// others changed that very part.
    pub fn apply<'a>(&mut self, d: &'a mut Arc<Document>, history: impl IntoIterator<Item = &'a mut Arc<Document>>) -> Result<bool, Error> {
        let mut changed = self.link.take_changed();
        if !self.dropped.is_empty() {
            changed.entry(FIELD.to_string()).or_default().append(&mut self.dropped);
        }
        let arrived = self.link.media().take_arrived();
        if !std::mem::take(&mut self.behind) && !arrived && changed.values().all(BTreeSet::is_empty) {
            return Ok(false);
        }
        check_schema(&self.link)?;
        let none = BTreeSet::new();
        let of = |map: &str| changed.get(map).unwrap_or(&none);
        let delta = Delta { nodes: of(NODE), places: of(PLACE), fields: of(FIELD) };
        let old = self.synced.clone();
        let was = flat(&old)?;
        let tree = self.read_tree(&was, delta.nodes);
        let shared = if delta.fields.is_empty() { Fields::new() } else { self.shared_fields() };
        let mut new = if delta.fields.is_empty() {
            old.as_ref().clone()
        } else {
            from_fields(&shared, Some(&old), old.peek_next_id(), &mut self.link.media())?
        };
        if arrived {
            self.link.media().fill(&mut new);
        }
        new.layers = tree.build(ROOT);
        let first = lane(self.link.peer());
        free_ids(&mut new, first);
        let new = Arc::new(new);
        self.synced = new.clone();
        let ids = |keys: &BTreeSet<String>| -> HashSet<u64> { keys.iter().filter_map(|k| id_of(k)).collect() };
        let (mut nodes, mut places, index) = (ids(delta.nodes), ids(delta.places), tree.index());
        // A group that comes back takes in what was in it, though nobody wrote those places. An
        // object that had no layer left shows again with a new one.
        let was = was.index();
        nodes.extend(index.keys().filter(|id| !was.contains_key(id)));
        places.extend(index.iter().filter(|(id, (p, _))| was.get(id).is_some_and(|(q, _)| q != p)).map(|(id, _)| *id));
        let old_frame = (!delta.fields.is_empty()).then(|| frame(&old));

        // Steps share documents, so each is done once and they share the result.
        let mut done: HashMap<*const Document, Arc<Document>> = HashMap::from([(Arc::as_ptr(&old), new.clone())]);
        let mut held = vec![old.clone()];
        for h in std::iter::once(d).chain(history) {
            let at = Arc::as_ptr(h);
            if let Some(n) = done.get(&at) {
                *h = n.clone();
                continue;
            }
            let mut now = match &old_frame {
                None => h.as_ref().clone(),
                // Most steps changed no field: they take the shared ones as they are.
                Some(f) if frame(h) == *f => {
                    let mut now = new.as_ref().clone();
                    now.set_next_id(h.peek_next_id());
                    now
                }
                Some(_) => rebase_fields(h, delta.fields, &shared, &mut self.link.media())?,
            };
            if arrived {
                self.link.media().fill(&mut now);
            }
            now.layers = if nodes.is_empty() && places.is_empty() { h.layers.clone() } else { rebase(&h.layers, &nodes, &places, &tree, &index) };
            // An object of this person's that someone else changed is now in the steps from before
            // it was drawn: going back to one must not give its id out again. The step's own
            // counter is past the objects it had.
            let next = if in_lane(first, h.peek_next_id()) { h.peek_next_id() } else { first };
            now.set_next_id(next.max(new.peek_next_id()));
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
        let shared = self.shared_fields();
        let mut d = from_fields(&shared, None, lane(self.link.peer()), &mut self.link.media())?;
        d.layers = self.read_tree(&Flat::default(), &BTreeSet::new()).build(ROOT);
        Ok(d)
    }
}

/// `d` with the `changed` fields as the shared document has them, and no objects.
fn rebase_fields(d: &Document, changed: &BTreeSet<String>, shared: &Fields, media: &mut Media) -> Result<Document, Error> {
    let mut mine = fields(&frame(d), media)?;
    for k in changed {
        match shared.get(k) {
            Some(v) => mine.insert(k.clone(), v.clone()),
            None => mine.remove(k),
        };
    }
    from_fields(&mine, Some(d), d.peek_next_id(), media)
}

/// Where two documents first differ in what a room holds; `None` when they hold the same.
pub fn difference(a: &Document, b: &Document) -> Option<String> {
    let mut media = Media::default();
    let (x, y) = match (fields(&frame(a), &mut media), fields(&frame(b), &mut media)) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use vectorcraft_doc::ImageBlob;

    /// Pictures on their way: hash and bytes.
    type Sent = Vec<(String, Arc<Vec<u8>>)>;

    /// Someone who joined a room with one picture, "a", and has no bytes yet.
    fn waiting() -> (Replica, Arc<Document>, Sent) {
        let mut d = Document::new(10.0, 10.0);
        d.images.insert("a".into(), ImageBlob::new("image/png", vec![1, 2, 3]));
        let one = Link::new();
        Replica::seed(one.clone(), &Arc::new(d)).expect("seed");
        let link = Link::new();
        link.import(&one.snapshot().expect("snapshot")).expect("import");
        let (r, d) = Replica::join(link).expect("join");
        (r, d, one.take_media())
    }

    fn sync(r: &mut Replica, d: &mut Arc<Document>) {
        r.flush(d).expect("flush");
        r.apply(d, []).expect("apply");
        assert_eq!(difference(d, &r.materialize().expect("read")), None);
    }

    #[test]
    fn no_entry_keeps_people_out() {
        let good = fields(&frame(&Document::new(10.0, 10.0)), &mut Media::default()).expect("fields");
        assert!(good.keys().any(|k| k.matches('/').count() == 3), "a group with a swatch");
        let keys: BTreeSet<String> =
            good.keys().cloned().chain(parts::PARTS.iter().map(|(p, _)| p.to_string())).chain(["variables".into()]).collect();
        for k in &keys {
            let below = format!("{k}/");
            let bare: Fields = good.iter().filter(|(g, _)| !g.starts_with(&below)).map(|(g, v)| (g.clone(), v.clone())).collect();
            for v in
                ["null", "5", "\"x\"", "[]", "[1]", "[\"x\"]", "{}", "{\"x\":1}", "{\"name\":5}", r#"{"name":"x","swatches":5}"#, r#"{"datasets":5}"#]
            {
                for mut room in [good.clone(), bare.clone()] {
                    room.insert(k.clone(), v.into());
                    let room = readable(room);
                    assert_eq!(without_bytes(&room, None, 1).map(drop), Ok(()), "{k} = {v}");
                    // An earlier document takes in the entry without those below it.
                    let mut step = bare.clone();
                    step.extend(room.get_key_value(k).map(|(k, v)| (k.clone(), v.clone())));
                    assert_eq!(without_bytes(&step, None, 1).map(drop), Ok(()), "{k} = {v} in an earlier document");
                }
            }
        }
    }

    #[test]
    fn a_waiting_picture_copied_before_its_bytes_came_gets_them_too() {
        let (mut r, mut d, media) = waiting();
        let copy = d.images["a"].clone();
        for (hash, bytes) in &media {
            assert!(r.link.put_media(hash, bytes.as_ref().clone()));
        }
        sync(&mut r, &mut d);
        Arc::make_mut(&mut d).images.insert("b".into(), copy);
        sync(&mut r, &mut d);
        assert!(d.images["b"].bytes.as_slice() == [1, 2, 3]);
    }

    #[test]
    fn a_picture_emptied_or_gone_here_stays_in_the_room() {
        let (mut r, mut d, _) = waiting();
        Arc::make_mut(&mut d).images.insert("a".into(), ImageBlob::new("image/png", Vec::new()));
        r.flush(&d).expect("flush");
        assert_eq!(r.materialize().map(|d| r.link.missing_media_of(&d, &HashSet::from(["a".to_string()])).len()), Ok(1));
        Arc::make_mut(&mut d).images.clear();
        sync(&mut r, &mut d);
        assert!(d.images.contains_key("a"));
    }

    #[test]
    fn a_picture_whose_bytes_nobody_has_is_given_by_who_puts_it_in_again() {
        let (mut r, mut d, media) = waiting();
        assert!(r.link.take_media().is_empty());
        Arc::make_mut(&mut d).images.insert("a".into(), ImageBlob::new("image/png", vec![1, 2, 3]));
        sync(&mut r, &mut d);
        assert_eq!(r.link.take_media(), media);
        assert!(r.link.missing_media().is_empty());
    }
}
