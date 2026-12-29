//! Two and more people in one room: sessions that exchange only the bytes a server relays.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeSet;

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
fn exchange(people: &mut [Person]) {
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
    }
}

/// As [`exchange`], after which nobody is in the middle of something: all are in step with the room.
fn sync(people: &mut [Person]) {
    exchange(people);
    for (i, p) in people.iter().enumerate() {
        assert_eq!(p.s.collab_stopped(p.doc), None);
        assert_eq!(p.s.collab_check(p.doc), None, "person {i} is in step with the room");
    }
    if people.iter().any(|p| !p.link.missing_media().is_empty()) {
        return;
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

/// While the second person waits for something, the first draws one object and deletes `old`.
fn meanwhile(p: &mut [Person], old: u64) -> u64 {
    let new = p[0].rect(100.0);
    p[0].select(&[old]);
    p[0].run("edit.clear", json!({}));
    exchange(p);
    assert!(p[1].has(new) && !p[1].has(old), "it shows at once");
    new
}

#[test]
fn a_script_that_waits_keeps_what_another_person_does_meanwhile() {
    for stops in [false, true] {
        let mut p = room(2, |_| {});
        let old = p[0].rect(300.0);
        sync(&mut p);
        p[1].s.script_frames = true;
        let source = "vc.run('shape.rectangle', {x: 1, y: 1, width: 5, height: 5}); $.sleep(200); vc.run('shape.rectangle', {x: 9, y: 9, width: 5, height: 5});";
        p[1].run("script.run", json!({"source": source, "name": "t.js"}));
        assert!(p[1].s.script_pump().is_none(), "it waits");
        let before = p[0].d().node_count();
        let new = meanwhile(&mut p, old);
        assert_eq!(p[0].d().node_count(), before);
        if stops {
            p[1].s.script_interrupt().set();
        }
        let ended = (0..500).find_map(|_| {
            std::thread::sleep(std::time::Duration::from_millis(10));
            p[1].s.script_pump()
        });
        assert_eq!(ended.expect("ends").is_err(), stops);
        sync(&mut p);
        let drew = if stops { 0 } else { 2 };
        for p in &p {
            assert!(p.has(new) && !p.has(old), "stopped {stops}");
            assert_eq!(p.d().node_count(), before + drew, "stopped {stops}: what the script drew");
        }
        if !stops {
            p[1].run("edit.undo", json!({}));
            sync(&mut p);
            for p in &p {
                assert!(p.has(new) && !p.has(old), "after the undo of the script");
                assert_eq!(p.d().node_count(), before);
            }
        }
    }
}

/// A plug-in runs on the selection of `s` and waits for the answer to a command call.
fn begin_plug_in(s: &mut Session) {
    let (id, grant) = ("test.engine.waits", json!(["doc.read", "doc.write", "commands"]));
    let manifest = format!(r#"{{"id":"{id}","name":"Test","kind":"filter","api":2,"permissions":{grant},"commandAllowlist":["select.all"]}}"#);
    let wasm = wat::parse_str(vectorcraft_plugins::wat::with_imports(&manifest, "", "", r#"{"objects":[]}"#)).expect("wat");
    s.allow_plugin_grants_from_requests();
    let install = json!({"dataBase64": vectorcraft_format::base64_encode(&wasm), "grant": grant, "replace": true});
    s.execute("plugin.install", &install).expect("installs");
    vectorcraft_engine::cmd::plugin::FilterRun::begin_calls(s, "plugin.run", &json!({"id": id})).expect("begins");
}

#[test]
fn a_canceled_plug_in_run_keeps_what_another_person_did_meanwhile() {
    let mut p = room(2, |_| {});
    let [own, old] = [p[1].rect(10.0), p[0].rect(300.0)];
    sync(&mut p);
    p[1].select(&[own]);
    begin_plug_in(&mut p[1].s);
    let new = meanwhile(&mut p, old);
    p[1].s.end_plugin_calls();
    sync(&mut p);
    assert!(p.iter().all(|p| p.has(own) && p.has(new) && !p.has(old)));
}

#[test]
fn redo_after_a_canceled_undo_group_keeps_what_another_person_did() {
    let mut p = room(2, |_| {});
    let a = p[0].rect(10.0);
    sync(&mut p);
    p[0].run("edit.undo", json!({}));
    sync(&mut p);
    p[0].run("edit.undoGroup.begin", json!({}));
    p[0].rect(60.0);
    let c = p[1].rect(200.0);
    exchange(&mut p);
    p[0].run("edit.undoGroup.end", json!({"cancel": true}));
    p[0].run("edit.redo", json!({}));
    sync(&mut p);
    assert!(p.iter().all(|p| p.has(a) && p.has(c)));
}

fn symbols(p: &Person) -> Vec<&str> {
    p.d().symbols.iter().map(|s| s.name.as_str()).filter(|n| n.len() == 1).collect()
}

fn art(p: &Person, name: &str) -> Value {
    serde_json::to_value(&p.d().symbols.iter().find(|s| s.name == name).expect("the symbol").art).expect("json")
}

fn symbol(p: &mut [Person], name: &str) {
    let id = p[0].rect(20.0);
    p[0].run("symbol.new", json!({"name": name, "ids": [id]}));
}

#[test]
fn a_symbol_made_while_another_person_edits_one_stays() {
    let mut p = room(2, |_| {});
    symbol(&mut p, "A");
    sync(&mut p);
    let before = art(&p[1], "A");
    p[1].run("symbol.edit", json!({"name": "A"}));
    p[1].rect(40.0);
    symbol(&mut p, "B");
    exchange(&mut p);
    p[1].run("symbol.exitEditing", json!({}));
    sync(&mut p);
    let edited = art(&p[1], "A");
    for p in &p {
        assert_eq!(symbols(p), ["A", "B"]);
        assert_eq!(art(p, "A"), edited);
    }
    // The exit, the object and the entry.
    for _ in 0..3 {
        p[1].run("edit.undo", json!({}));
    }
    sync(&mut p);
    for p in &p {
        assert_eq!(symbols(p), ["A", "B"], "after the undo");
        assert_eq!(art(p, "A"), before);
    }
}

#[test]
fn what_two_people_add_to_the_lists_at_once_stays() {
    let mut p = room(2, |_| {});
    p[0].run("swatch.newGroup", json!({"name": "G", "colors": ["#010203"]}));
    let drawn = [p[0].rect(10.0), p[1].rect(100.0)];
    sync(&mut p);
    let named = ["Mine", "Theirs"];
    for ((p, name), id) in p.iter_mut().zip(named).zip(drawn) {
        p.run("swatch.new", json!({"name": name, "color": "#112233"}));
        p.run("swatch.new", json!({"name": format!("{name} in G"), "color": "#112233", "group": "G"}));
        p.run("artboard.new", json!({"name": name}));
        p.run("graphicStyle.new", json!({"name": name, "id": id}));
        p.run("symbol.new", json!({"name": name, "ids": [id]}));
        p.run("brush.new", json!({"name": name, "type": "calligraphic"}));
        // Each goes on alone, as while the connection is away.
        p.s.collab_sync();
    }
    sync(&mut p);
    for p in &p {
        let d = p.d();
        let group = d.swatch_groups.iter().find(|g| g.name == "G").expect("the group");
        for name in named {
            assert!(d.swatches.iter().any(|s| s.name == name), "the swatch {name}");
            assert!(group.swatches.iter().any(|s| s.name == format!("{name} in G")), "the swatch {name} of the group");
            assert!(d.artboards.iter().any(|a| a.name == name), "the artboard {name}");
            assert!(d.graphic_styles.iter().any(|g| g.name == name), "the graphic style {name}");
            assert!(d.symbols.iter().any(|s| s.name == name), "the symbol {name}");
            assert!(d.unknown["brushes"].as_array().is_some_and(|all| all.iter().any(|b| b["name"] == name)), "the brush {name}");
        }
    }
    for _ in 0..2 {
        p[0].run("edit.undo", json!({}));
    }
    sync(&mut p);
    assert!(p.iter().all(|p| p.d().symbols.iter().any(|s| s.name == "Theirs") && !p.d().symbols.iter().any(|s| s.name == "Mine")));
}

#[test]
fn undoing_the_first_brush_keeps_the_default_ones() {
    let brushes = |p: &Person| vectorcraft_brush::library(p.d()).into_iter().map(|b| b.name).collect::<BTreeSet<_>>();
    for (shared_first, at_once) in [(true, false), (true, true), (false, false)] {
        let mine = json!({"name": "Mine", "type": "calligraphic"});
        let mut p = room(2, |s| {
            if !shared_first {
                s.execute("brush.new", &mine).expect("a brush");
            }
        });
        let mut want = brushes(&p[0]);
        if shared_first {
            p[0].run("brush.new", mine.clone());
            sync(&mut p);
        } else {
            want.remove("Mine");
        }
        if at_once {
            p[0].run("edit.undo", json!({}));
        }
        p[1].run("brush.new", json!({"name": "Theirs", "type": "calligraphic"}));
        if !at_once {
            sync(&mut p);
            p[0].run("edit.undo", json!({}));
        }
        sync(&mut p);
        want.insert("Theirs".into());
        assert!(want.len() > 2, "there are default brushes");
        for p in &p {
            assert_eq!(brushes(p), want, "shared first: {shared_first}, at once: {at_once}");
        }
    }
}

#[test]
fn two_people_who_delete_each_others_artboard_keep_a_document_with_one() {
    let mut p = room(2, |_| {});
    p[0].run("artboard.new", json!({"name": "Second"}));
    sync(&mut p);
    for (i, p) in p.iter_mut().enumerate() {
        p.run("artboard.delete", json!({"index": i}));
    }
    sync(&mut p);
    assert_eq!(p[0].d().artboards.len(), 1);
    p[1].run("artboard.new", json!({"name": "Third"}));
    sync(&mut p);
    assert!(p.iter().all(|p| p.d().artboards.len() == 2 && p.d().artboards.iter().any(|a| a.name == "Third")));
}

#[test]
fn redo_steps_from_before_symbol_editing_take_nothing_of_others_along() {
    let mut p = room(2, |_| {});
    symbol(&mut p, "A");
    sync(&mut p);
    p[0].rect(80.0);
    p[0].run("edit.undo", json!({}));
    p[0].run("symbol.edit", json!({"name": "A"}));
    p[0].run("edit.undo", json!({}));
    sync(&mut p);
    let theirs = p[1].rect(200.0);
    sync(&mut p);
    p[0].run("edit.redo", json!({}));
    p[0].run("symbol.exitEditing", json!({}));
    let _ = p[0].s.execute("edit.redo", &json!({}));
    sync(&mut p);
    assert!(p.iter().all(|p| p.has(theirs)));
}

#[test]
fn canceling_a_part_of_an_undo_group_keeps_what_another_person_did() {
    for drew_before in [false, true] {
        let mut p = room(2, |_| {});
        p[0].run("edit.undoGroup.begin", json!({}));
        let before = drew_before.then(|| p[0].rect(40.0));
        let scope = p[0].s.begin_undo_scope().expect("a document");
        let mine = p[0].rect(20.0);
        let theirs = p[1].rect(200.0);
        exchange(&mut p);
        p[0].s.end_undo_scope(scope, true);
        p[0].run("edit.undoGroup.end", json!({}));
        sync(&mut p);
        for p in &p {
            assert!(p.has(theirs) && !p.has(mine) && before.is_none_or(|b| p.has(b)), "drew before: {drew_before}");
        }
    }
}

#[test]
fn a_script_that_waits_in_symbol_editing_still_edits_the_symbol() {
    let mut p = room(2, |_| {});
    symbol(&mut p, "A");
    sync(&mut p);
    let (layers, before) = (p[0].d().layers.len(), art(&p[0], "A"));
    p[1].s.script_frames = true;
    let source = "vc.run('symbol.edit', {name: 'A'}); $.sleep(200); vc.run('shape.rectangle', {x: 9, y: 9, width: 5, height: 5}); vc.run('symbol.exitEditing', {});";
    p[1].run("script.run", json!({"source": source, "name": "t.js"}));
    assert!(p[1].s.script_pump().is_none(), "it waits");
    symbol(&mut p, "B");
    exchange(&mut p);
    let ended = (0..500).find_map(|_| {
        std::thread::sleep(std::time::Duration::from_millis(10));
        p[1].s.script_pump()
    });
    ended.expect("ends").expect("runs");
    sync(&mut p);
    for p in &p {
        assert_eq!(symbols(p), ["A", "B"]);
        assert_eq!(p.d().layers.len(), layers, "the layer of the editing mode is gone");
        assert_ne!(art(p, "A"), before, "the script drew in the symbol");
    }
}

#[test]
fn a_room_opened_while_a_plug_in_runs_stays_open() {
    let mut p = room(1, |_| {});
    let own = p[0].rect(10.0);
    let mut s = Session::new();
    s.execute("file.new", &json!({"width": 400, "height": 300})).expect("a document");
    s.execute("shape.rectangle", &json!({"x": 1, "y": 1, "width": 5, "height": 5})).expect("draws");
    begin_plug_in(&mut s);
    sync(&mut p);
    let link = Link::new();
    link.import(&p[0].link.snapshot().expect("snapshot")).expect("import");
    let i = s.collab_join(link.clone(), "Room").expect("join");
    let doc = s.documents()[i].uid;
    s.end_plugin_calls();
    p.push(Person { s, link, doc });
    let theirs = p[0].rect(60.0);
    sync(&mut p);
    assert!(p[1].has(own) && p[1].has(theirs));
}

/// A small PNG.
fn png() -> Vec<u8> {
    vectorcraft_trace::Raster::from_fn(8, 8, |x, y| if (x + y) % 2 == 0 { [200, 0, 0, 255] } else { [0, 0, 200, 255] }).encode_png()
}

fn place(p: &mut Person) {
    p.run("file.place", json!({"name": "p.png", "dataBase64": vectorcraft_format::base64_encode(&png()), "link": false}));
}

fn pictures(d: &Document) -> Vec<(String, usize)> {
    d.images.iter().map(|(k, b)| (k.clone(), b.bytes.len())).collect()
}

#[test]
fn a_picture_one_places_reaches_the_other_through_the_media_store() {
    let mut p = room(2, |_| {});
    place(&mut p[0]);
    let id = p[0].s.active().expect("open").selection.objects[0].0;
    sync(&mut p);
    let up = p[0].link.take_media();
    assert_eq!(up.len(), 1);
    assert!(p[0].link.take_media().is_empty(), "it is handed out once");
    assert!(p[0].link.snapshot().expect("snapshot").len() < 20_000);
    assert_eq!(p[1].link.missing_media(), [up[0].0.clone()]);
    assert!(pictures(p[1].d()).iter().all(|(_, len)| *len == 0));

    // Work on it before its bytes are here writes nothing over its hash.
    p[1].select(&[id]);
    p[1].run("object.move", json!({"dx": 5, "dy": 7}));
    p[1].run("edit.copy", json!({}));
    p[1].run("edit.paste", json!({}));
    sync(&mut p);
    assert!(p[1].link.take_media().is_empty());
    assert!(pictures(p[0].d()).iter().all(|(_, len)| *len > 0), "the one who has it keeps it");

    assert!(!p[1].link.put_media(&up[0].0, vec![1]));
    assert!(p[1].link.put_media(&up[0].0, up[0].1.as_ref().clone()));
    sync(&mut p);
    assert!(p[1].link.missing_media().is_empty());
    let whole = pictures(p[0].d());
    assert_eq!(whole, pictures(p[1].d()));
    for undo in ["edit.undo", "edit.undo", "edit.redo", "edit.redo"] {
        p[1].run(undo, json!({}));
        assert!(pictures(p[1].d()).iter().all(|(_, len)| *len > 0), "{undo} brings no empty picture back");
        sync(&mut p);
    }
    assert_eq!(pictures(p[0].d()), whole);
    p[1].select(&[id]);
    p[1].run("edit.copy", json!({}));
    p[1].run("edit.paste", json!({}));
    sync(&mut p);
    assert_eq!(pictures(p[0].d()), pictures(p[1].d()));
}

#[test]
fn a_picture_undone_and_redone_keeps_its_bytes_for_everyone() {
    let mut p = room(2, |_| {});
    place(&mut p[0]);
    sync(&mut p);
    for (hash, bytes) in p[0].link.take_media() {
        assert!(p[1].link.put_media(&hash, bytes.as_ref().clone()));
    }
    p[0].run("edit.undo", json!({}));
    sync(&mut p);
    p[0].run("edit.redo", json!({}));
    sync(&mut p);
    assert!(p[0].link.take_media().is_empty(), "the store has it already");
    assert!(p[1].link.missing_media().is_empty());
    assert!(!pictures(p[1].d()).is_empty());
    assert!(pictures(p[1].d()).iter().all(|(_, len)| *len > 0));
}

/// Hands everything uploaded to everyone.
fn deliver(people: &mut [Person]) {
    let sent: Vec<_> = people.iter().flat_map(|p| p.link.take_media()).collect();
    for p in people.iter() {
        for hash in p.link.missing_media() {
            if let Some((_, bytes)) = sent.iter().find(|(h, _)| *h == hash) {
                assert!(p.link.put_media(&hash, bytes.as_ref().clone()));
            }
        }
    }
    sync(people);
}

#[test]
fn pictures_two_people_make_at_once_stay_apart() {
    let mut p = room(3, |_| {});
    for (who, size) in [(0, 10), (1, 20)] {
        p[who].run("shape.rectangle", json!({"x": 50 * who, "y": 0, "width": size, "height": size}));
        p[who].run("object.rasterize", json!({"ppi": 72}));
    }
    let made: Vec<_> = p[..2].iter().map(|p| p.d().images.iter().map(|(k, b)| (k.clone(), b.bytes.clone())).collect::<Vec<_>>()).collect();
    assert!(made.iter().all(|m| m.len() == 1) && made[0][0].1 != made[1][0].1);
    sync(&mut p);
    deliver(&mut p);
    for p in &p {
        for (key, bytes) in made.iter().flatten() {
            assert!(p.d().images.get(key).is_some_and(|b| b.bytes == *bytes), "{key}");
        }
    }
}

#[test]
fn an_undo_leaves_the_picture_another_person_uses_too() {
    for how in ["duplicate", "place", "paste"] {
        let mut p = room(3, |_| {});
        place(&mut p[0]);
        let id = p[0].s.active().expect("open").selection.objects[0].0;
        sync(&mut p);
        deliver(&mut p);
        p[1].select(&[id]);
        match how {
            "duplicate" => drop(p[1].run("edit.duplicate", json!({}))),
            "place" => place(&mut p[1]),
            _ => {
                p[1].run("edit.copy", json!({}));
                p[1].run("edit.paste", json!({}));
            }
        }
        sync(&mut p);
        for step in ["edit.undo", "edit.redo", "edit.undo"] {
            p[0].run(step, json!({}));
            sync(&mut p);
            for p in &p {
                assert_eq!(p.has(id), step == "edit.redo", "{how}");
                assert!(pictures(p.d()).iter().all(|(_, len)| *len > 0) && !p.d().images.is_empty(), "{how}: {step}");
            }
        }
    }
}

#[test]
fn placing_a_picture_again_brings_back_the_bytes_that_were_lost() {
    let mut p = room(3, |_| {});
    place(&mut p[0]);
    sync(&mut p);
    assert_eq!(p[0].link.take_media().len(), 1);
    p.remove(0);
    place(&mut p[0]);
    sync(&mut p);
    deliver(&mut p);
    for p in &p {
        assert!(p.link.missing_media().is_empty() && !p.d().images.is_empty());
        assert!(pictures(p.d()).iter().all(|(_, len)| *len > 0));
    }
}

#[test]
fn a_font_the_file_carries_draws_its_type_for_the_one_who_joins() {
    use kurbo::Shape;
    use vectorcraft_doc::{CharStyle, FILE_FONT_MIME, FileFont, FileFonts, ImageBlob, Node, NodeKind, TextObject};
    use vectorcraft_text::{FileFontInfo, FileGlyph, FontDb, build_file_font};
    let named = CharStyle { font_family: "Room Boxes".into(), font_style: "Regular".into(), ..Default::default() };
    let mut doc = Document::new(100.0, 100.0);
    let outline = kurbo::Rect::new(50.0, 0.0, 450.0, 700.0).to_path(0.1);
    let glyphs = ['H', 'i'].map(|ch| FileGlyph { ch, outline: outline.clone(), advance: 500.0 });
    let info = FileFontInfo { family: "Room Boxes".into(), style: "Regular".into(), postscript: "RoomBoxes".into(), ..Default::default() };
    let blob = ImageBlob::new(FILE_FONT_MIME, build_file_font(&info, &glyphs).expect("a font"));
    let key = blob.content_key();
    doc.images.insert(key.clone(), blob);
    let mut text = TextObject::point(kurbo::Point::new(10.0, 50.0), "Hi", named);
    text.file_fonts = Some(Box::new(FileFonts::new(vec![FileFont { family: "Room Boxes".into(), style: "Regular".into(), key }], "Hi")));
    let id = doc.alloc_id();
    let layer = doc.layers[0].id;
    doc.insert(Some(layer), 0, Node::new(id, NodeKind::Text(Box::new(text)))).expect("insert");
    let _ = FontDb::global().bind_document_file_fonts(&mut doc);

    let mut p = room(2, |s| {
        let i = s.add_document(doc, None);
        assert_eq!(s.active().map(|d| d.uid), Some(s.documents()[i].uid));
    });
    let drawn = |p: &Person| {
        let NodeKind::Text(t) = &p.d().node(id).expect("the type").kind else { panic!("type") };
        FontDb::global().file_faces(t).iter().any(Option::is_some)
    };
    assert!(drawn(&p[0]) && !drawn(&p[1]));
    for (hash, bytes) in p[0].link.take_media() {
        assert!(p[1].link.put_media(&hash, bytes.as_ref().clone()));
    }
    sync(&mut p);
    assert!(drawn(&p[1]));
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
            for person in &mut p {
                for _ in 0..r.below(3) {
                    let ids: Vec<u64> = {
                        let mut ids = Vec::new();
                        person.d().visit_stored(|n, _| ids.push(n.id.0));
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
                    let _ = person.s.execute("select.set", &json!({"ids": [pick, other]}));
                    done += usize::from(person.s.execute(id, &params).is_ok());
                }
            }
            sync(&mut p);
        }
    }
    assert!(done > 1000, "only {done} steps did something");
}

/// The group that `id` is in.
fn group_of(p: &Person, id: u64) -> u64 {
    let mut group = 0;
    p.d().visit_stored(|n, _| {
        if n.children().is_some_and(|c| c.iter().any(|x| x.id.0 == id)) {
            group = n.id.0;
        }
    });
    group
}

/// Two people, and two objects in a group beside a third.
fn grouped() -> (Vec<Person>, [u64; 3], u64) {
    let mut p = room(2, |_| {});
    let ids = [p[0].rect(10.0), p[0].rect(100.0), p[0].rect(200.0)];
    sync(&mut p);
    p[0].select(&ids[..2]);
    p[0].run("object.group", json!({}));
    sync(&mut p);
    let group = group_of(&p[1], ids[0]);
    (p, ids, group)
}

#[test]
fn undoing_a_group_keeps_what_another_person_moved_into_it() {
    let (mut p, ids, group) = grouped();
    p[1].run("layer.move", json!({"ids": [ids[2]], "target": group, "place": "inside"}));
    sync(&mut p);
    assert_eq!(group_of(&p[0], ids[2]), group);
    p[0].run("edit.undo", json!({}));
    sync(&mut p);
    assert!(p.iter().all(|p| ids.iter().all(|id| p.has(*id))));
}

#[test]
fn ungrouping_keeps_what_another_person_moves_in_at_once() {
    let (mut p, ids, group) = grouped();
    p[0].select(&[group]);
    p[0].run("object.ungroup", json!({}));
    p[1].run("layer.move", json!({"ids": [ids[2]], "target": group, "place": "inside"}));
    sync(&mut p);
    assert!(p.iter().all(|p| ids.iter().all(|id| p.has(*id))));
    // It is where the group was, and can be worked on.
    p[1].select(&[ids[2]]);
    p[1].run("object.move", json!({"dx": 5, "dy": 7}));
    sync(&mut p);
}

#[test]
fn a_group_that_comes_back_has_what_was_moved_into_it() {
    let (mut p, ids, group) = grouped();
    p[0].select(&[group]);
    p[0].run("object.ungroup", json!({}));
    p[1].run("layer.move", json!({"ids": [ids[2]], "target": group, "place": "inside"}));
    sync(&mut p);
    p[0].run("edit.undo", json!({}));
    sync(&mut p);
    assert!(p.iter().all(|p| group_of(p, ids[0]) == group && p.has(ids[2])));
}

/// Whether `id` is in `group`, or in a group in it.
fn inside(p: &Person, id: u64, group: u64) -> bool {
    let up = std::iter::successors(Some(id), |id| Some(group_of(p, *id)).filter(|up| *up != 0));
    up.skip(1).any(|up| up == group)
}

#[test]
fn bringing_a_group_back_shows_everyone_the_same_and_loses_nothing_after() {
    for taken_apart in ["object.ungroup", "edit.clear"] {
        let (mut p, ids, group) = grouped();
        let more = [p[0].rect(10.0), p[0].rect(100.0)];
        p[0].select(&more);
        p[0].run("object.group", json!({}));
        sync(&mut p);
        let outer = group_of(&p[1], more[0]);
        p[1].run("layer.move", json!({"ids": [group], "target": outer, "place": "inside"}));
        p[1].run("layer.move", json!({"ids": [ids[2]], "target": group, "place": "inside"}));
        p[0].select(&[group]);
        p[0].run(taken_apart, json!({}));
        sync(&mut p);
        assert!(p.iter().all(|p| p.has(ids[2])), "{taken_apart}");
        // The room puts the object into the group again, and so does the page that undid.
        p[0].run("edit.undo", json!({}));
        sync(&mut p);
        let goes = inside(&p[0], ids[2], outer);
        p[0].select(&[outer]);
        p[0].run("edit.clear", json!({}));
        sync(&mut p);
        assert!(p.iter().all(|p| p.has(ids[2]) != goes), "{taken_apart}: only what was seen in the group goes with it");
    }
}

#[test]
fn what_is_drawn_after_undoing_a_group_takes_nothing_of_others_along() {
    // In the frame after the undo, or in the same one.
    for frames in [true, false] {
        let mut p = room(2, |_| {});
        let first = p[0].d().layers[0].id.0;
        let second = p[0].run("layer.new", json!({}))["id"].as_u64().expect("an id");
        p[0].run("layer.setCurrent", json!({"id": first}));
        let [c, a, b] = [p[0].rect(10.0), p[0].rect(100.0), p[0].rect(200.0)];
        sync(&mut p);
        p[0].select(&[a, b]);
        p[0].run("object.group", json!({}));
        sync(&mut p);
        let group = group_of(&p[1], a);
        p[1].run("layer.move", json!({"ids": [c], "target": group, "place": "inside"}));
        p[0].run("edit.undo", json!({}));
        if frames {
            sync(&mut p);
        }
        p[0].run("layer.setCurrent", json!({"id": second}));
        let new = p[0].rect(300.0);
        assert_ne!(new, group);
        sync(&mut p);
        assert_eq!((group_of(&p[0], c), group_of(&p[1], c)), (first, first));
        p[0].run("layer.delete", json!({"ids": [second]}));
        sync(&mut p);
        assert!(p[0].has(c) && p[1].has(c));
    }
}

#[test]
fn moving_one_of_two_groups_out_of_a_loop_shows_everyone_the_same() {
    let (mut p, _, one) = grouped();
    let more = [p[0].rect(10.0), p[0].rect(100.0)];
    p[0].select(&more);
    p[0].run("object.group", json!({}));
    p[0].run("layer.new", json!({}));
    sync(&mut p);
    let two = group_of(&p[1], more[0]);
    let top = p[0].d().layers.last().expect("a layer").id.0;
    p[0].run("layer.move", json!({"ids": [one], "target": two, "place": "inside"}));
    p[1].run("layer.move", json!({"ids": [two], "target": one, "place": "inside"}));
    sync(&mut p);
    let inner = if inside(&p[0], one, two) { one } else { two };
    p[0].run("layer.move", json!({"ids": [inner], "target": top, "place": "inside"}));
    sync(&mut p);
    assert!(p.iter().all(|p| p.has(one) && p.has(two)));
}

/// Sends everyone an entry of the room's document that no engine wrote; `None` deletes it.
/// Returns what was there.
fn intrude(people: &mut [Person], map: &str, key: &str, value: Option<&str>) -> Option<String> {
    let link = Link::new();
    link.import(&people[0].link.snapshot().expect("snapshot")).expect("import");
    let entries = link.doc().get_map(map);
    let was = entries.get(key).and_then(|v| v.into_value().ok()).and_then(|v| v.into_string().ok()).map(|s| s.to_string());
    match value {
        Some(value) => entries.insert(key, value).expect("writes"),
        None => entries.delete(key).expect("deletes"),
    }
    link.doc().commit();
    let update = link.take_local().expect("an update");
    for p in people {
        p.link.import(&update).expect("import");
    }
    was
}

#[test]
fn an_entry_that_does_not_read_never_stops_the_room() {
    let mut p = room(2, |_| {});
    let a = p[0].rect(10.0);
    sync(&mut p);
    let layer = p[0].d().layers[0].id.0;
    let (object, whole_layer) = (p[0].json(a).to_string(), serde_json::to_string(p[0].d().layers[0].as_ref()).expect("json"));
    let (on_layer, looped) = (format!("{layer} 9"), "901 9");
    let entries = [
        ("field", "artboards", "{\"not\":1}"),
        ("field", "artboards/9", "1"),
        ("field", "swatches/x", "{\"name\":1}"),
        ("field", "swatch_groups/x/swatches/y", "{}"),
        ("field", "swatch_groups/x", "{\"name\":\"x\"}"),
        ("field", "unknown", "7"),
        ("field", "version", "[]"),
        ("field", "no such field", "{"),
        // An object that says it is another, and ids no object may have.
        ("node", "777", object.as_str()),
        ("place", "777", on_layer.as_str()),
        ("node", "0", whole_layer.as_str()),
        ("place", "0", "0 9"),
        ("node", "-1", object.as_str()),
        ("node", "0901", object.as_str()),
        ("node", "x", "{}"),
        ("place", "x", "y"),
        // A layer in itself, and one in an object that holds nothing.
        ("place", "900", "900 9"),
        ("place", "901", looped),
    ];
    for (map, key, value) in entries {
        // What was there is put back after, so that each entry is tried alone.
        let was = intrude(&mut p, map, key, Some(value));
        sync(&mut p);
        let b = p[0].rect(50.0);
        sync(&mut p);
        assert!(p[1].has(b), "{map} {key} = {value}");
        let link = Link::new();
        link.import(&p[1].link.snapshot().expect("snapshot")).expect("import");
        Session::new().collab_join(link, "Room").unwrap_or_else(|e| panic!("{map} {key} = {value}: {e}"));
        intrude(&mut p, map, key, was.as_deref());
        sync(&mut p);
    }
    assert!(p.iter().all(|p| p.has(a)));
}

/// As [`random_work_ends_the_same_for_everyone`], with updates that come late and in part, and
/// objects moved between groups that others take apart.
#[test]
fn random_work_with_late_updates_ends_the_same_for_everyone() {
    let seeds = std::env::var("VECTORCRAFT_COLLAB_SEEDS").ok().and_then(|s| s.parse().ok()).unwrap_or(60u64);
    let mut done = 0;
    for seed in 1..=seeds {
        let mut r = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let mut p = room(3, |_| {});
        for i in 0..5 {
            p[0].rect(f64::from(i) * 60.0);
        }
        sync(&mut p);
        let mut inbox: Vec<Vec<Vec<u8>>> = vec![Vec::new(); 3];
        for _ in 0..60 {
            let who = r.below(3);
            let mut ids = Vec::new();
            p[who].d().visit_stored(|n, _| ids.push(n.id.0));
            let (pick, other) = (ids[r.below(ids.len())], ids[r.below(ids.len())]);
            let place = ["inside", "above", "below"][r.below(3)];
            let (id, params) = match r.below(12) {
                0 | 1 => ("shape.rectangle", json!({"x": r.below(300), "y": r.below(200), "width": 20, "height": 20})),
                2 => ("object.move", json!({"dx": r.below(20), "dy": 3})),
                3 | 4 => ("object.group", json!({})),
                5 => ("object.ungroup", json!({})),
                6 | 7 => ("layer.move", json!({"ids": [pick], "target": other, "place": place})),
                8 => ("edit.clear", json!({})),
                9 | 10 => ("edit.undo", json!({})),
                _ => ("edit.redo", json!({})),
            };
            let _ = p[who].s.execute("select.set", &json!({"ids": [pick, other]}));
            done += usize::from(p[who].s.execute(id, &params).is_ok());
            if r.below(3) == 0 {
                continue;
            }
            let take = r.below(4).min(inbox[who].len());
            for b in inbox[who].drain(..take) {
                p[who].link.import(&b).expect("import");
            }
            p[who].s.collab_sync();
            assert_eq!(p[who].s.collab_stopped(p[who].doc), None, "seed {seed}");
            assert_eq!(p[who].s.collab_check(p[who].doc), None, "seed {seed}: person {who} is in step with the room");
            if let Some(b) = p[who].link.take_local() {
                for (_, to) in inbox.iter_mut().enumerate().filter(|(i, _)| *i != who) {
                    to.push(b.clone());
                }
            }
        }
        for (p, inbox) in p.iter_mut().zip(inbox) {
            for b in inbox {
                p.link.import(&b).expect("import");
            }
        }
        sync(&mut p);
        sync(&mut p);
    }
    assert!(done > 20 * usize::try_from(seeds).expect("a count"), "only {done} steps did something");
}

#[test]
fn a_room_of_the_schema_before_is_not_opened() {
    let p = room(1, |_| {});
    let link = Link::new();
    link.import(&p[0].link.snapshot().expect("snapshot")).expect("import");
    // Its Pucker & Bloat amounts would draw twice as strong.
    link.doc().get_map("meta").insert("schema", 2).expect("writes");
    link.doc().commit();
    let refused = Session::new().collab_join(link, "Room").expect_err("another schema").to_string();
    assert!(refused.contains("schema 2"), "{refused}");
}

#[test]
fn a_closed_document_of_a_room_is_not_reopened_without_its_room() {
    let mut p = room(2, |_| {});
    let s = &mut p[1].s;
    s.execute("file.new", &json!({"name": "Own"})).expect("a document");
    s.keep_closed(None, |s| s.execute("file.close", &json!({"index": 1}))).expect("closes");
    s.keep_closed(None, |s| s.execute("file.close", &json!({"index": 0}))).expect("closes");
    let listed: Vec<_> = s.closed_documents().iter().map(|c| c.title()).collect();
    assert_eq!(listed, ["Own"]);
}
