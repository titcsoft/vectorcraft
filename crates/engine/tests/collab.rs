//! Two and more people in one room: sessions that exchange only the bytes a server relays.

use serde_json::{Value, json};
use vectorcraft_doc::{Document, NodeId};
use vectorcraft_engine::Session;
use vectorcraft_engine::collab::Link;

struct Person {
    s: Session,
    link: Link,
    doc: u64,
}

impl Person {
    fn run(&mut self, id: &str, params: Value) -> Value {
        self.s.execute(id, &params).unwrap_or_else(|e| panic!("{id}: {e}"))
    }

    fn rect(&mut self, x: f64) -> u64 {
        self.run("shape.rectangle", json!({"x": x, "y": 10, "width": 50, "height": 50}))["id"].as_u64().expect("an id")
    }

    fn select(&mut self, ids: &[u64]) {
        self.run("select.set", json!({"ids": ids}));
    }

    fn d(&self) -> &Document {
        &self.s.documents().iter().find(|d| d.uid == self.doc).expect("open").doc
    }

    fn has(&self, id: u64) -> bool {
        self.d().node(NodeId(id)).is_some()
    }

    fn json(&self, id: u64) -> Value {
        serde_json::to_value(self.d().node(NodeId(id)).expect("the object")).expect("json")
    }
}

/// `n` people in one room, the first of whom seeded it.
fn room(n: usize, start: impl FnOnce(&mut Session)) -> Vec<Person> {
    let mut s = Session::new();
    s.execute("file.new", &json!({"width": 400, "height": 300})).expect("a document");
    start(&mut s);
    let link = Link::new();
    s.collab_seed(link.clone()).expect("seed");
    let doc = s.active().expect("open").uid;
    let mut people = vec![Person { s, link, doc }];
    for _ in 1..n {
        let link = Link::new();
        link.import(&people[0].link.snapshot().expect("snapshot")).expect("import");
        let mut s = Session::new();
        let i = s.collab_join(link.clone(), "Room").expect("join");
        let doc = s.documents()[i].uid;
        people.push(Person { s, link, doc });
    }
    sync(&mut people);
    people
}

/// Everyone sends what they changed, then takes in the others'.
fn sync(people: &mut [Person]) {
    let mut sent = Vec::new();
    for (i, p) in people.iter_mut().enumerate() {
        p.s.collab_sync();
        sent.extend(p.link.take_local().map(|b| (i, b)));
    }
    for (i, p) in people.iter_mut().enumerate() {
        for (_, b) in sent.iter().filter(|(from, _)| *from != i) {
            p.link.import(b).expect("import");
        }
        p.s.collab_sync();
        assert_eq!(p.s.collab_stopped(p.doc), None);
        assert_eq!(p.s.collab_check(p.doc), None, "person {i} is in step with the room");
    }
    for p in people.iter().skip(1) {
        assert_eq!(vectorcraft_collab::difference(people[0].d(), p.d()), None);
    }
}

#[test]
fn what_one_draws_the_other_sees() {
    let mut p = room(2, |s| drop(s.execute("shape.rectangle", &json!({"x": 10, "y": 10, "width": 50, "height": 50}))));
    let [a, b] = [p[0].rect(100.0), p[1].rect(200.0)];
    assert_ne!(a, b, "each numbers objects from a range of their own");
    sync(&mut p);
    assert!(p.iter().all(|p| p.has(a) && p.has(b)));
}

#[test]
fn a_move_and_a_new_fill_of_different_objects_both_stay() {
    let mut p = room(2, |_| {});
    let [a, b] = [p[0].rect(10.0), p[0].rect(100.0)];
    sync(&mut p);
    let (a_was, b_was) = (p[0].json(a), p[0].json(b));
    p[0].select(&[a]);
    p[0].run("object.move", json!({"dx": 5, "dy": 7}));
    p[1].select(&[b]);
    p[1].run("paint.setFill", json!({"color": "#ff0000"}));
    sync(&mut p);
    for p in &p {
        assert_ne!(p.json(a), a_was);
        assert_ne!(p.json(b), b_was);
    }
}

#[test]
fn an_undo_takes_back_only_ones_own_work() {
    let mut p = room(2, |_| {});
    let a = p[0].rect(10.0);
    sync(&mut p);
    let b = p[1].rect(100.0);
    sync(&mut p);
    p[0].run("edit.undo", json!({}));
    sync(&mut p);
    assert!(p.iter().all(|p| !p.has(a) && p.has(b)));
    p[0].run("edit.redo", json!({}));
    sync(&mut p);
    assert!(p.iter().all(|p| p.has(a) && p.has(b)));
}

#[test]
fn an_id_is_not_given_out_again_after_undoing_what_someone_changed() {
    let mut p = room(2, |_| {});
    let a = p[0].rect(10.0);
    sync(&mut p);
    p[1].select(&[a]);
    p[1].run("object.move", json!({"dx": 5, "dy": 7}));
    sync(&mut p);
    p[0].run("edit.undo", json!({}));
    sync(&mut p);
    let b = p[0].rect(100.0);
    sync(&mut p);
    assert_ne!(a, b);
    assert!(p.iter().all(|p| p.has(a) && p.has(b)), "the other person's change keeps the object");
}

#[test]
fn objects_keep_their_id_and_look_through_a_group_made_by_another() {
    let mut p = room(2, |_| {});
    let [a, b] = [p[0].rect(10.0), p[0].rect(100.0)];
    sync(&mut p);
    p[0].select(&[a, b]);
    p[0].run("object.group", json!({}));
    p[1].select(&[a]);
    p[1].run("paint.setFill", json!({"color": "#00ff00"}));
    let green = p[1].json(a);
    sync(&mut p);
    for p in &p {
        assert_eq!(p.json(a), green);
        assert!(p.d().index_path(NodeId(a)).is_some_and(|at| at.len() == 3), "layer, group, object");
    }
}

#[test]
fn a_reader_cannot_edit_and_still_follows() {
    let mut p = room(2, |_| {});
    let doc = p[1].doc;
    p[1].s.collab_set_read_only(doc, true);
    assert!(p[1].s.execute("shape.rectangle", &json!({"x": 1, "y": 1, "width": 5, "height": 5})).is_err());
    let a = p[0].rect(10.0);
    sync(&mut p);
    assert!(p[1].has(a));
    p[1].select(&[a]);
    assert!(p[1].s.collab_presence(doc, None).is_some_and(|here| here.selected == [NodeId(a)]));
}

/// A small generator: the same steps for the same seed, with no dependency.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n.max(1) as u64) as usize
    }
}

#[test]
fn random_work_ends_the_same_for_everyone() {
    let mut done = 0;
    for seed in 1..=60u64 {
        let mut r = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let mut p = room(3, |_| {});
        for i in 0..4 {
            p[0].rect(f64::from(i) * 60.0);
        }
        sync(&mut p);
        for _ in 0..12 {
            for who in 0..3 {
                for _ in 0..r.below(3) {
                    let ids: Vec<u64> = {
                        let mut ids = Vec::new();
                        p[who].d().visit_stored(|n, _| ids.push(n.id.0));
                        ids
                    };
                    let pick = ids[r.below(ids.len())];
                    let other = ids[r.below(ids.len())];
                    let (id, params) = match r.below(9) {
                        0 | 1 => ("shape.rectangle", json!({"x": r.below(300), "y": r.below(200), "width": 20, "height": 20})),
                        2 => ("object.move", json!({"dx": r.below(20), "dy": 3})),
                        3 => ("paint.setFill", json!({"color": format!("#{:06x}", r.below(1 << 24))})),
                        4 => ("object.group", json!({})),
                        5 => ("edit.clear", json!({})),
                        6 => ("edit.undo", json!({})),
                        7 => ("edit.redo", json!({})),
                        _ => ("layer.new", json!({})),
                    };
                    // A step may not apply to what is selected; it then changes nothing.
                    let _ = p[who].s.execute("select.set", &json!({"ids": [pick, other]}));
                    done += usize::from(p[who].s.execute(id, &params).is_ok());
                }
            }
            sync(&mut p);
        }
    }
    assert!(done > 1000, "only {done} steps did something");
}
