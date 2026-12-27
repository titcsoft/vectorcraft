//! Files into rooms and back.

use serde_json::json;
use vectorcraft_collab::difference;
use vectorcraft_doc::NodeId;
use vectorcraft_engine::Session;
use vectorcraft_engine::collab::Link;
use vectorcraft_headless::{Error, Imported, Limits, export, import, media_refs, open, to_pdf};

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
    assert!(open(&snapshot, &room.media).expect("open").node(NodeId(id)).is_some());
    let out = String::from_utf8(export(&snapshot, &room.media, &Limits::default()).expect("export")).expect("text");
    assert!(out.contains("<svg") && out.contains("0044cc") && out.contains("ff8800"), "{out}");
    let again = import(out.as_bytes(), &Limits::default()).expect("the export opens");
    assert!(!again.snapshot.is_empty());
}

/// As a server writes it, which may not read a font file.
#[test]
fn an_svg_keeps_its_text() {
    vectorcraft_headless::isolated();
    let text = |x: u32, text: &str| format!(r#"<text x="{x}" y="80" font-family="Arial" font-size="12">{text}</text>"#);
    let svg = SVG.replace("</svg>", &format!("{}{}</svg>", text(20, "Tiếng Việt"), text(90, "漢字")));
    let room = import(svg.as_bytes(), &Limits::default()).expect("import");
    let out = String::from_utf8(export(&room.snapshot, &room.media, &Limits::default()).expect("export")).expect("text");
    assert!(out.contains("Tiếng Việt") && out.contains("漢字") && out.contains("Arial"), "{out}");
}

#[test]
fn a_native_file_comes_back_native() {
    let mut s = Session::new();
    s.execute("file.new", &json!({"width": 200, "height": 100})).expect("new");
    s.execute("shape.ellipse", &json!({"x": 20, "y": 20, "width": 50, "height": 50})).expect("draw");
    let file = s.active().map(|d| vectorcraft_format::save(&d.doc, false)).expect("open");
    let room = import(&file, &Limits::default()).expect("import");
    let out = export(&room.snapshot, &room.media, &Limits::default()).expect("export");
    assert!(out == export(&room.snapshot, &room.media, &Limits::default()).expect("export"), "the same file each time");
    let (a, b) = (vectorcraft_format::load(&file).expect("load"), vectorcraft_format::load(&out).expect("load"));
    assert_eq!(a.layers, b.layers);
}

#[test]
fn an_ai_file_comes_back_as_an_ai_file_that_holds_the_whole_document() {
    vectorcraft_headless::isolated();
    let mut s = Session::new();
    s.execute("document.open", &json!({"name": "a.svg", "dataBase64": vectorcraft_format::base64_encode(SVG.as_bytes())})).expect("open");
    let ai = s.execute("document.export", &json!({"format": "ai"})).expect("export");
    let ai = vectorcraft_format::base64_decode(ai["dataBase64"].as_str().expect("bytes")).expect("base64");
    let room = import(&ai, &Limits::default()).expect("import");
    let out = export(&room.snapshot, &room.media, &Limits::default()).expect("export");
    assert!(out.starts_with(b"%PDF"), "a file other apps open too");
    assert!(out == export(&room.snapshot, &room.media, &Limits::default()).expect("export"), "the same file each time");
    let again = import(&out, &Limits::default()).expect("the export opens");
    let doc = |r: &Imported| open(&r.snapshot, &r.media).expect("open");
    assert_eq!(difference(&doc(&room), &doc(&again)), None);
}

/// Illustrator gets a stroke inside a path as a filled outline.
#[test]
fn an_ai_file_says_beforehand_what_other_apps_lose() {
    vectorcraft_headless::isolated();
    let mut s = Session::new();
    s.execute("file.new", &json!({"width": 200, "height": 100})).expect("new");
    s.execute("shape.rectangle", &json!({"x": 20, "y": 20, "width": 50, "height": 50})).expect("draw");
    s.execute("stroke.set", &json!({"align": "inside", "weight": 4})).expect("a stroke inside the path");
    let ai = s.execute("document.export", &json!({"format": "ai"})).expect("export");
    let ai = vectorcraft_format::base64_decode(ai["dataBase64"].as_str().expect("bytes")).expect("base64");
    let room = import(&ai, &Limits::default()).expect("import");
    assert!(room.lost_on_save.iter().any(|w| w.contains("other apps")), "{:?}", room.lost_on_save);
}

/// An SVG with a picture in it.
fn with_picture() -> String {
    let png = vectorcraft_trace::Raster::from_fn(2, 2, |x, _| [9, 80, x as u8, 255]);
    let png = vectorcraft_format::base64_encode(&png.encode_png());
    SVG.replace("</svg>", &format!(r#"<image x="5" y="5" width="20" height="20" href="data:image/png;base64,{png}"/></svg>"#))
}

#[test]
fn pictures_go_to_the_media_store_and_come_back_whole() {
    let svg = with_picture();
    let mut s = Session::new();
    s.execute("document.open", &json!({"name": "a.svg", "dataBase64": vectorcraft_format::base64_encode(svg.as_bytes())})).expect("open");
    let native = s.active().map(|d| vectorcraft_format::save(&d.doc, false)).expect("open");
    for (file, is_native) in [(svg.as_bytes(), false), (native.as_slice(), true)] {
        let room = import(file, &Limits::default()).expect("import");
        assert_eq!(room.media.len(), 1);
        assert_eq!(media_refs(&room.snapshot).expect("refs"), [room.media[0].0.clone()]);
        assert!(!room.snapshot.windows(4).any(|w| w == b"\x89PNG"), "the document holds no picture");
        let missing = Err(Error::Missing(vec![room.media[0].0.clone()]));
        assert_eq!(export(&room.snapshot, &[], &Limits::default()), missing);
        let out = export(&room.snapshot, &room.media, &Limits::default()).expect("export");
        let again = import(&out, &Limits::default()).expect("the export opens");
        assert_eq!(again.media, room.media, "the same bytes");
        if is_native {
            let (a, b) = (vectorcraft_format::load(file).expect("load"), vectorcraft_format::load(&out).expect("load"));
            assert!(a.images == b.images && !a.images.is_empty());
        }
    }
}

#[test]
fn a_picture_that_is_lost_and_deleted_does_not_stop_the_export() {
    let room = import(with_picture().as_bytes(), &Limits::default()).expect("import");
    let link = Link::new();
    link.import(&room.snapshot).expect("import");
    let mut s = Session::new();
    s.collab_join(link.clone(), "Room").expect("join");
    let mut ids = Vec::new();
    s.active().expect("open").doc.visit_images(|n, _| ids.push(n.id.0));
    s.execute("select.set", &json!({"ids": ids})).expect("select");
    s.execute("edit.clear", &json!({})).expect("delete");
    s.collab_sync();
    let snapshot = link.snapshot().expect("snapshot");
    assert_eq!(media_refs(&snapshot), Ok(Vec::new()));
    let out = String::from_utf8(export(&snapshot, &[], &Limits::default()).expect("export")).expect("text");
    assert!(out.contains("0044cc") && !out.contains("<image"), "{out}");
}

#[test]
fn a_room_without_pictures_names_no_media() {
    let room = import(SVG.as_bytes(), &Limits::default()).expect("import");
    assert!(room.media.is_empty());
    assert_eq!(media_refs(&room.snapshot), Ok(Vec::new()));
}

#[test]
fn a_file_is_drawn_as_a_pdf_with_a_page_for_each_artboard() {
    vectorcraft_headless::isolated();
    let mut s = Session::new();
    s.execute("file.new", &json!({"width": 200, "height": 100})).expect("new");
    s.execute("artboard.new", &json!({"x": 300, "y": 0, "width": 50, "height": 60})).expect("a second artboard");
    s.execute("shape.ellipse", &json!({"x": 20, "y": 20, "width": 50, "height": 50})).expect("draw");
    let file = s.active().map(|d| vectorcraft_format::save(&d.doc, false)).expect("open");
    let pdf = to_pdf(&file, &Limits::default()).expect("draw");
    assert!(pdf.starts_with(b"%PDF"));
    let mut drawn = Session::new();
    drawn.execute("document.open", &json!({"name": "a.pdf", "dataBase64": vectorcraft_format::base64_encode(&pdf)})).expect("open the PDF");
    assert_eq!(drawn.active().map(|d| d.doc.artboards.len()), Some(2));
    assert_eq!(to_pdf(b"PK", &Limits::default()).expect_err("not a drawing"), Error::UnknownFormat);
}

#[test]
fn what_is_not_a_drawing_or_too_large_is_refused() {
    assert_eq!(import(b"plain text", &Limits::default()).err(), Some(Error::UnknownFormat));
    let small = Limits { max_input: 3, ..Limits::default() };
    assert!(matches!(import(SVG.as_bytes(), &small).err(), Some(Error::TooBig(_))));
}
