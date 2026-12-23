//! VectorCraft with no window, for a server that seeds co-editing rooms from files and exports them.
//!
//! [`import`] opens a file as File › Open does and writes it into an empty room exactly as a
//! person's seed does. Before the snapshot is returned it is read back and compared with the
//! document that was written (the gate): a document the room would hold differently is refused.
//!
//! [`export`] reads a room's snapshot as a person joining does. A room seeded from an SVG is
//! written as an SVG, any other as a `.vectorcraft`, which keeps everything.
//!
//! Each call is bounded: the input size is capped and the call runs under a deadline. A deadline
//! can only abandon a call that does not return, not stop it, so the caller should still run each
//! call in a process of its own with a memory limit, as collab-server does.
#![doc(test(attr(deny(unsafe_code))))]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

use std::sync::mpsc;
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
            Error::Panic => write!(f, "internal error"),
        }
    }
}

impl std::error::Error for Error {}

pub struct Imported {
    pub snapshot: Vec<u8>,
    pub schema: u32,
    /// What the reader could not bring over from the file.
    pub left_out: Vec<String>,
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

fn failed(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn join(snapshot: &[u8]) -> Result<(Session, u64, Link), Error> {
    let link = Link::reader();
    link.import(snapshot).map_err(|e| Error::Room(failed(e)))?;
    let mut s = Session::new();
    let i = s.collab_join(link.clone(), "Room").map_err(|e| Error::Room(failed(e)))?;
    let doc = s.documents().get(i).map(|d| d.uid).ok_or_else(|| Error::Room("the room did not open".into()))?;
    Ok((s, doc, link))
}

/// Writes a file into a new room.
pub fn import(file: &[u8], limits: &Limits) -> Result<Imported, Error> {
    too_big(file, limits)?;
    let format = sniff(file).ok_or(Error::UnknownFormat)?;
    let file = file.to_vec();
    bounded(limits, move || {
        let mut s = Session::new();
        let data = vectorcraft_format::base64_encode(&file);
        drop(file);
        let opened =
            s.execute("document.open", &json!({"name": format!("room.{format}"), "dataBase64": data})).map_err(|e| Error::Read(failed(e)))?;
        let left_out =
            opened.get("warnings").and_then(Value::as_array).into_iter().flatten().filter_map(|w| w.as_str().map(str::to_string)).collect();
        let link = Link::new();
        s.collab_seed(link.clone()).map_err(|e| Error::Room(failed(e)))?;
        link.set_format(format).map_err(|e| Error::Room(failed(e)))?;
        let snapshot = link.snapshot().map_err(|e| Error::Room(failed(e)))?;
        let seeded = s.active().map(|d| d.doc.clone()).ok_or(Error::Panic)?;
        if let Some(d) = difference(&seeded, &open(&snapshot)?) {
            return Err(Error::Gate(d));
        }
        Ok(Imported { snapshot, schema: SCHEMA, left_out })
    })
}

/// Reads a room's snapshot into a document.
pub fn open(snapshot: &[u8]) -> Result<Document, Error> {
    let (s, doc, _) = join(snapshot)?;
    s.documents().iter().find(|d| d.uid == doc).map(|d| d.doc.as_ref().clone()).ok_or(Error::Panic)
}

/// Writes a room's snapshot as a file.
pub fn export(snapshot: &[u8], limits: &Limits) -> Result<Vec<u8>, Error> {
    too_big(snapshot, limits)?;
    let snapshot = snapshot.to_vec();
    bounded(limits, move || {
        let (mut s, _, link) = join(&snapshot)?;
        let format = if link.format().as_deref() == Some("svg") { "svg" } else { "vectorcraft" };
        let out = s.execute("document.export", &json!({"format": format})).map_err(|e| Error::Write(failed(e)))?;
        match (out.get("dataBase64").and_then(Value::as_str), out.get("data").and_then(Value::as_str)) {
            (Some(b), _) => vectorcraft_format::base64_decode(b).ok_or_else(|| Error::Write("the export is damaged".into())),
            (None, Some(text)) => Ok(text.as_bytes().to_vec()),
            _ => Err(Error::Write("the export holds no file".into())),
        }
    })
}
