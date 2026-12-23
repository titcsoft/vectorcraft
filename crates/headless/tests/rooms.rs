//! Files into rooms and back.

use serde_json::json;
use vectorcraft_doc::NodeId;
use vectorcraft_engine::Session;
use vectorcraft_engine::collab::Link;
use vectorcraft_headless::{Error, Limits, export, import, open};

const SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="100"><rect x="10" y="10" width="40" height="30" fill="#ff8800"/><g><circle cx="120" cy="50" r="20" fill="#0044cc"/><path d="M10 90 L60 60 L110 90 Z"/></g></svg>"##;

#[test]
fn an_svg_is_edited_in_a_room_and_comes_back_as_an_svg() {
    let room = import(SVG.as_bytes(), &Limits::default()).expect("import");
    let link = Link::new();
    link.import(&room.snapshot).expect("import");
    let mut s = Session::new();
    s.collab_join(link.clone(), "Room").expect("join");
    let id = s.execute("shape.rectangle", &json!({"x": 150, "y": 5, "width": 11, "height": 13})).expect("draw")["id"].as_u64().expect("an id");
    s.collab_sync();
    let snapshot = link.snapshot().expect("snapshot");
    assert!(open(&snapshot).expect("open").node(NodeId(id)).is_some());
    let out = String::from_utf8(export(&snapshot, &Limits::default()).expect("export")).expect("text");
    assert!(out.contains("<svg") && out.contains("0044cc") && out.contains("ff8800"), "{out}");
    let again = import(out.as_bytes(), &Limits::default()).expect("the export opens");
    assert!(!again.snapshot.is_empty());
}

#[test]
fn a_native_file_comes_back_native() {
    let mut s = Session::new();
    s.execute("file.new", &json!({"width": 200, "height": 100})).expect("new");
    s.execute("shape.ellipse", &json!({"x": 20, "y": 20, "width": 50, "height": 50})).expect("draw");
    let file = s.active().map(|d| vectorcraft_format::save(&d.doc, false)).expect("open");
    let room = import(&file, &Limits::default()).expect("import");
    let out = export(&room.snapshot, &Limits::default()).expect("export");
    assert!(out == export(&room.snapshot, &Limits::default()).expect("export"), "the same file each time");
    let (a, b) = (vectorcraft_format::load(&file).expect("load"), vectorcraft_format::load(&out).expect("load"));
    assert_eq!(a.layers, b.layers);
}

#[test]
fn what_is_not_a_drawing_or_too_large_is_refused() {
    assert_eq!(import(b"plain text", &Limits::default()).err(), Some(Error::UnknownFormat));
    let small = Limits { max_input: 3, ..Limits::default() };
    assert!(matches!(import(SVG.as_bytes(), &small).err(), Some(Error::TooBig(_))));
}
