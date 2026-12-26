//! The byte side of a replica, which a host can hold apart from the document.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use loro::event::{Diff, DiffEvent};
use loro::{ContainerID, EventTriggerKind, ExportMode, LoroDoc, LoroValue, ValueOrContainer};

use vectorcraft_doc::Document;

use crate::media::Media;
use crate::schema::{FORMAT_KEY, META, SCHEMA};

#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    /// Loro refused an operation or an update.
    Loro(String),
    /// Loro panicked on an update: the document can no longer be used.
    Panic,
    /// The room's document has another schema.
    Schema(i64),
    /// Seeding needs an empty document.
    NotEmpty,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Loro(e) => write!(f, "the co-editing document refused a change: {e}"),
            Error::Panic => write!(f, "the co-editing document broke on an update"),
            Error::Schema(s) => write!(f, "the room's document has schema {s}, and this VectorCraft reads schema {SCHEMA}"),
            Error::NotEmpty => write!(f, "the room already holds a document"),
        }
    }
}

impl std::error::Error for Error {}

/// The entries imports changed and no apply has taken yet, by root container.
pub(crate) type Changed = BTreeMap<String, BTreeSet<String>>;

/// The document, how much of this replica's own history it has already handed out, and the bytes the
/// room keeps apart from the document. Clones share all three.
#[derive(Clone)]
pub struct Link {
    doc: LoroDoc,
    taken: Arc<AtomicI32>,
    changed: Arc<Mutex<Changed>>,
    media: Arc<Mutex<Media>>,
}

impl Default for Link {
    fn default() -> Self {
        Link::new()
    }
}

impl std::fmt::Debug for Link {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Link").field("peer", &self.peer()).finish_non_exhaustive()
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn note(changed: &mut Changed, e: &DiffEvent<'_>) {
    if e.triggered_by != EventTriggerKind::Import {
        return;
    }
    for c in &e.events {
        if let (ContainerID::Root { name, .. }, Diff::Map(m)) = (c.target, &c.diff) {
            changed.entry(name.to_string()).or_default().extend(m.updated.keys().map(ToString::to_string));
        }
    }
}

impl Link {
    /// A new empty document. Loro gives it a random peer id, so no two sessions share one.
    pub fn new() -> Link {
        let doc = LoroDoc::new();
        let changed: Arc<Mutex<Changed>> = Arc::default();
        let into = changed.clone();
        doc.subscribe_root(Arc::new(move |e| note(&mut lock(&into), &e))).detach();
        Link { doc, taken: Arc::new(AtomicI32::new(0)), changed, media: Arc::default() }
    }

    /// A new empty document that only reads: its peer id is fixed, so what is made from one snapshot is
    /// the same each time. Never send what it writes to a room.
    pub fn reader() -> Link {
        let link = Link::new();
        // Refused only for a document with changes not committed yet.
        let _ = link.doc.set_peer_id(1);
        link
    }

    pub fn peer(&self) -> u64 {
        self.doc.peer_id()
    }

    /// The encoded version vector; empty for a document with no history.
    pub fn version(&self) -> Vec<u8> {
        let vv = self.doc.oplog_vv();
        if vv.is_empty() { Vec::new() } else { vv.encode() }
    }

    /// Imports an update or snapshot from another replica. A replica attached to this document
    /// takes it into its document at its next apply.
    pub fn import(&self, bytes: &[u8]) -> Result<(), Error> {
        match catch_unwind(AssertUnwindSafe(|| self.doc.import(bytes))) {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(e)) => Err(Error::Loro(e.to_string())),
            Err(_) => Err(Error::Panic),
        }
    }

    fn own_end(&self) -> i32 {
        self.doc.oplog_vv().get(&self.doc.peer_id()).copied().unwrap_or(0)
    }

    /// Whether [`Link::take_local`] would return something.
    pub fn has_local(&self) -> bool {
        self.own_end() > self.taken.load(Ordering::Relaxed)
    }

    /// This replica's changes not taken yet, as one update.
    pub fn take_local(&self) -> Option<Vec<u8>> {
        let peer = self.doc.peer_id();
        let mut from = self.doc.oplog_vv();
        let end = from.get(&peer).copied().unwrap_or(0);
        let taken = self.taken.load(Ordering::Relaxed);
        if end <= taken {
            return None;
        }
        if taken == 0 {
            from.remove(&peer);
        } else {
            from.insert(peer, taken);
        }
        let bytes = self.doc.export(ExportMode::updates(&from)).ok()?;
        self.taken.store(end, Ordering::Relaxed);
        Some(bytes)
    }

    /// The whole document as a snapshot.
    pub fn snapshot(&self) -> Result<Vec<u8>, Error> {
        self.doc.export(ExportMode::Snapshot).map_err(|e| Error::Loro(e.to_string()))
    }

    /// Notes the format of the file the room was seeded from (`svg`, …), which an export writes
    /// again.
    pub fn set_format(&self, format: &str) -> Result<(), Error> {
        self.doc.get_map(META).insert(FORMAT_KEY, format).map_err(|e| Error::Loro(e.to_string()))?;
        self.doc.commit();
        Ok(())
    }

    pub fn format(&self) -> Option<String> {
        match self.doc.get_map(META).get(FORMAT_KEY)? {
            ValueOrContainer::Value(LoroValue::String(s)) => Some(s.to_string()),
            _ => None,
        }
    }

    /// The bytes this replica wrote a hash for since the last call, by that sha256 in hex: for the
    /// host to put in the room's media store.
    pub fn take_media(&self) -> Vec<(String, Arc<Vec<u8>>)> {
        self.media().take_outbox()
    }

    /// The hashes the document names whose bytes this replica lacks: for the host to fetch from the
    /// room's media store and hand to [`Link::put_media`]. Until then those pictures show empty.
    pub fn missing_media(&self) -> Vec<String> {
        self.media().missing()
    }

    /// The same for the pictures of `d` named in `keys` alone.
    pub fn missing_media_of(&self, d: &Document, keys: &HashSet<String>) -> Vec<String> {
        self.media().missing_in(d.images.iter().filter(|(k, _)| keys.contains(*k)).map(|(_, b)| b))
    }

    /// Takes `bytes` as the bytes `sha256` names; the next apply gives them to what lacked them.
    /// Returns `false`, taking nothing, when they aren't its bytes.
    pub fn put_media(&self, sha256: &str, bytes: Vec<u8>) -> bool {
        self.media().put(sha256, bytes)
    }

    pub(crate) fn media(&self) -> MutexGuard<'_, Media> {
        lock(&self.media)
    }

    pub fn doc(&self) -> &LoroDoc {
        &self.doc
    }

    pub(crate) fn take_changed(&self) -> Changed {
        std::mem::take(&mut *lock(&self.changed))
    }
}
