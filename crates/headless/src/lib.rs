//! VectorCraft with no window, for a server that seeds co-editing rooms from files and exports them.
//!
//! [`import`] opens a file as File › Open does and writes it into an empty room exactly as a
//! person's seed does. Before the snapshot is returned it is read back and compared with the
//! document that was written (the gate): a document the room would hold differently is refused.
//!
//! A room's document holds the hashes of its pictures, not their bytes: [`Imported::media`] are those of
//! the file, and [`media_refs`] names those an [`export`] must be given: a picture that no object uses
//! any more is not among them.
//!
//! [`export`] reads a room's snapshot as a person joining does and writes a file of the kind the
//! room came from: an SVG, a `.vectorcraft`, or for a PDF or `.ai` file a PDF-compatible `.ai`,
//! which is both. That file carries the native document, so VectorCraft opens it whole;
//! [`Imported::lost_on_save`] says beforehand what other apps don't get of it.
//!
//! [`to_pdf`] draws a file with no room: a page for each artboard, for a server's previews.
//!
//! Each call is bounded: the input size is capped and the call runs under a deadline. A deadline
//! can only abandon a call that does not return, not stop it, so the caller should still run each
//! call in a process of its own with a memory limit, as collab-server does.
#![doc(test(attr(deny(unsafe_code))))]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

use std::sync::{Arc, mpsc};
use std::time::Duration;

use serde_json::{Value, json};
use vectorcraft_collab::difference;
use vectorcraft_doc::Document;
use vectorcraft_engine::Session;
use vectorcraft_engine::collab::Link;

pub const SCHEMA: u32 = vectorcraft_engine::collab::SCHEMA;

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// The most bytes of file or snapshot a call accepts.
    pub max_input: usize,
    pub deadline: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { max_input: 64 << 20, deadline: Duration::from_secs(90) }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    UnknownFormat,
    Read(String),
    TooBig(String),
    Timeout(Duration),
    Room(String),
    /// The room would hold the document otherwise than the file does: where they first differ.
    Gate(String),
    Write(String),
    /// The room refers to bytes that were not given: their hashes.
    Missing(Vec<String>),
    Panic,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::UnknownFormat => write!(f, "not a drawing file (.vectorcraft, .svg, .pdf or .ai)"),
            Error::Read(e) => write!(f, "could not read the file: {e}"),
            Error::TooBig(e) => write!(f, "the document is too large: {e}"),
            Error::Timeout(d) => write!(f, "gave up after {d:?}"),
            Error::Room(e) => write!(f, "{e}"),
            Error::Gate(d) => write!(f, "a room would not hold this document as the file does ({d})"),
            Error::Write(e) => write!(f, "could not write the file: {e}"),
            Error::Missing(hashes) => write!(f, "the room's media store lacks {}", hashes.join(", ")),
            Error::Panic => write!(f, "internal error"),
        }
    }
}

impl std::error::Error for Error {}

/// Bytes by their sha256 in hex.
pub type Media = Vec<(String, Arc<Vec<u8>>)>;

pub struct Imported {
    pub snapshot: Vec<u8>,
    pub schema: u32,
    /// The bytes the snapshot refers to, by their sha256 in hex.
    pub media: Media,
    /// What the reader could not bring over from the file, and what people in the room don't see.
    pub left_out: Vec<String>,
    /// What the file held that a file written from the room lacks, for other apps too.
    pub lost_on_save: Vec<String>,
}

fn bounded<T: Send + 'static>(limits: &Limits, work: impl FnOnce() -> Result<T, Error> + Send + 'static) -> Result<T, Error> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("vectorcraft-headless".into())
        .stack_size(64 << 20)
        .spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).unwrap_or(Err(Error::Panic));
            let _ = tx.send(result);
        })
        .map_err(|e| Error::Room(format!("starting a worker: {e}")))?;
    rx.recv_timeout(limits.deadline).unwrap_or(Err(Error::Timeout(limits.deadline)))
}

fn too_big(bytes: &[u8], limits: &Limits) -> Result<(), Error> {
    if bytes.len() > limits.max_input {
        return Err(Error::TooBig(format!("{} bytes, more than {}", bytes.len(), limits.max_input)));
    }
    Ok(())
}

/// Keeps this process to the fonts compiled into it, so that no call looks at the system's files:
/// for a server's sandboxed job, which is stopped if it does. Call it before anything else here. Text
/// keeps the font its file names; only how it is measured differs where that font is installed.
pub fn isolated() {
    vectorcraft_text::FontDb::use_compiled_in_only();
}

/// The format `file` is in, by what it holds.
fn sniff(file: &[u8]) -> Option<&'static str> {
    if file.starts_with(b"%PDF") {
        return Some("pdf");
    }
    let head = file.get(..4096).unwrap_or(file);
    let head = String::from_utf8_lossy(head);
    if head.contains("<svg") {
        return Some("svg");
    }
    // The native file is JSON, or that gzipped.
    (head.trim_start().starts_with('{') || file.starts_with(&[0x1f, 0x8b])).then_some("vectorcraft")
}

/// The format a room is written in, by the format of the file it was made from.
fn written_as(format: Option<&str>) -> &'static str {
    match format {
        Some("svg") => "svg",
        Some("pdf") => "ai",
        _ => "vectorcraft",
    }
}

/// The warnings in a command's reply.
fn warnings(reply: &Value) -> Vec<String> {
    reply.get("warnings").and_then(Value::as_array).into_iter().flatten().filter_map(|w| w.as_str().map(str::to_string)).collect()
}

fn write(s: &mut Session, format: &str) -> Result<Value, Error> {
    s.execute("document.export", &json!({"format": format})).map_err(|e| Error::Write(failed(e)))
}

fn failed(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// The hashes of the pictures the document uses that `link` has no bytes for.
fn missing(s: &Session, doc: u64, link: &Link) -> Result<Vec<String>, Error> {
    let d = s.documents().iter().find(|d| d.uid == doc).ok_or(Error::Panic)?;
    let used = vectorcraft_format::images_in_use(&d.doc).map_err(|e| Error::Room(failed(e)))?;
    Ok(link.missing_media_of(&d.doc, &used))
}

/// Opens a room as a person joining does. Every hash it refers to must be in `media`.
fn join(snapshot: &[u8], media: &[(String, Arc<Vec<u8>>)]) -> Result<(Session, u64, Link), Error> {
    let (s, doc, link) = enter(snapshot, media)?;
    let missing = missing(&s, doc, &link)?;
    if missing.is_empty() { Ok((s, doc, link)) } else { Err(Error::Missing(missing)) }
}

fn enter(snapshot: &[u8], media: &[(String, Arc<Vec<u8>>)]) -> Result<(Session, u64, Link), Error> {
    let link = Link::reader();
    link.import(snapshot).map_err(|e| Error::Room(failed(e)))?;
    for (hash, bytes) in media {
        link.put_media(hash, bytes.as_ref().clone());
    }
    let mut s = Session::new();
    let i = s.collab_join(link.clone(), "Room").map_err(|e| Error::Room(failed(e)))?;
    let doc = s.documents().get(i).map(|d| d.uid).ok_or_else(|| Error::Room("the room did not open".into()))?;
    Ok((s, doc, link))
}

/// Opens a file as File › Open does, and gives the reply with its warnings.
fn open_file(file: Vec<u8>, format: &str) -> Result<(Session, Value), Error> {
    let mut s = Session::new();
    let data = vectorcraft_format::base64_encode(&file);
    drop(file);
    let opened = s.execute("document.open", &json!({"name": format!("room.{format}"), "dataBase64": data})).map_err(|e| Error::Read(failed(e)))?;
    Ok((s, opened))
}

/// The file in an export's reply.
fn file_in(reply: &Value) -> Result<Vec<u8>, Error> {
    match (reply.get("dataBase64").and_then(Value::as_str), reply.get("data").and_then(Value::as_str)) {
        (Some(b), _) => vectorcraft_format::base64_decode(b).ok_or_else(|| Error::Write("the export is damaged".into())),
        (None, Some(text)) => Ok(text.as_bytes().to_vec()),
        _ => Err(Error::Write("the export holds no file".into())),
    }
}

/// Draws a file as a PDF with a page for each artboard.
pub fn to_pdf(file: &[u8], limits: &Limits) -> Result<Vec<u8>, Error> {
    too_big(file, limits)?;
    let format = sniff(file).ok_or(Error::UnknownFormat)?;
    let file = file.to_vec();
    bounded(limits, move || {
        let (mut s, _) = open_file(file, format)?;
        let reply = s.execute("document.export", &json!({"format": "pdf", "range": "all"})).map_err(|e| Error::Write(failed(e)))?;
        file_in(&reply)
    })
}

/// Writes a file into a new room.
pub fn import(file: &[u8], limits: &Limits) -> Result<Imported, Error> {
    too_big(file, limits)?;
    let format = sniff(file).ok_or(Error::UnknownFormat)?;
    let file = file.to_vec();
    bounded(limits, move || {
        let (mut s, opened) = open_file(file, format)?;
        let mut left_out = warnings(&opened);
        left_out.extend(s.collab_left_out());
        // An export has only the room to write from.
        let mut lost_on_save = left_out.clone();
        if format != "vectorcraft" {
            lost_on_save.extend(warnings(&write(&mut s, written_as(Some(format)))?));
        }
        let link = Link::new();
        s.collab_seed(link.clone()).map_err(|e| Error::Room(failed(e)))?;
        link.set_format(format).map_err(|e| Error::Room(failed(e)))?;
        let snapshot = link.snapshot().map_err(|e| Error::Room(failed(e)))?;
        let media = link.take_media();
        let seeded = s.active().map(|d| d.doc.clone()).ok_or(Error::Panic)?;
        if let Some(d) = difference(&seeded, &open(&snapshot, &media)?) {
            return Err(Error::Gate(d));
        }
        Ok(Imported { snapshot, schema: SCHEMA, media, left_out, lost_on_save })
    })
}

/// The hashes of the bytes a room refers to.
pub fn media_refs(snapshot: &[u8]) -> Result<Vec<String>, Error> {
    let (s, doc, link) = enter(snapshot, &[])?;
    missing(&s, doc, &link)
}

/// Reads a room's snapshot into a document. Every hash it refers to must be in `media`.
pub fn open(snapshot: &[u8], media: &[(String, Arc<Vec<u8>>)]) -> Result<Document, Error> {
    let (s, doc, _) = join(snapshot, media)?;
    s.documents().iter().find(|d| d.uid == doc).map(|d| d.doc.as_ref().clone()).ok_or(Error::Panic)
}

/// Writes a room's snapshot as a file. Every hash it refers to must be in `media`.
pub fn export(snapshot: &[u8], media: &[(String, Arc<Vec<u8>>)], limits: &Limits) -> Result<Vec<u8>, Error> {
    too_big(snapshot, limits)?;
    let (snapshot, media) = (snapshot.to_vec(), media.to_vec());
    bounded(limits, move || {
        let (mut s, _, link) = join(&snapshot, &media)?;
        file_in(&write(&mut s, written_as(link.format().as_deref()))?)
    })
}
