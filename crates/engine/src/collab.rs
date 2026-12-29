//! Co-editing an open document in a room: the engine's side of `vectorcraft-collab`.
//!
//! The document's [`Replica`] is kept in the session beside the open documents. The host calls
//! [`Session::collab_sync`] every frame: it writes what this person changed since into the room's
//! Loro document and takes in what others wrote. Nothing is written while a drag, a dialog's
//! preview, an undo group or an editing mode (symbol, pattern or opacity mask) is under way, so
//! what is cancelled is never sent. Others' changes still come in, except in an editing mode,
//! which shows art of its own.
//!
//! Undo stays the document's own stack of earlier documents. What others write goes into every
//! one of them too, so a step back takes back only what this person did, and leaves an object
//! alone once someone else has changed it since. The same holds for the documents a running script or
//! plug-in keeps aside while it waits.

use std::sync::Arc;

use vectorcraft_collab::Replica;
pub use vectorcraft_collab::{Error, Link, Presence, SCHEMA};
use vectorcraft_doc::Document;

use crate::{DocState, EngineError, History, Interaction, Result, Session, UndoGroup};

/// Undo steps a document in a room keeps: others' changes go into each.
const ROOM_UNDO: usize = 100;

const READ_ONLY: &str = "you can only view this shared document";

pub(crate) struct Room {
    doc: u64,
    replica: Replica,
    read_only: bool,
    stopped: Option<String>,
}

fn refused(e: &Error) -> EngineError {
    EngineError::Other(e.to_string())
}

fn in_editing_mode(d: &Document) -> bool {
    d.symbol_edit.is_some() || d.mask_edit.is_some() || d.pattern_edit.is_some()
}

/// The documents that Undo, Redo or a cancel can put back, except the redo steps parked in
/// [`History::symbol_edit_return`].
fn earlier<'a>(
    history: &'a mut History,
    group: &'a mut Option<UndoGroup>,
    interaction: &'a mut Option<Interaction>,
) -> impl Iterator<Item = &'a mut Arc<Document>> {
    let steps = history.undo.iter_mut().chain(&mut history.redo);
    let of_group = group.iter_mut().flat_map(|g| {
        let scopes = g.joined_scopes.iter_mut().flat_map(|s| std::iter::once(&mut s.doc).chain(&mut s.first));
        g.redo.iter_mut().chain(&mut g.earlier_redo).map(|s| &mut s.doc).chain(&mut g.first).chain(scopes)
    });
    steps.map(|s| &mut s.doc).chain(of_group).chain(interaction.iter_mut().map(|i| &mut i.doc))
}

/// Gives `st`'s documents the default brushes as brushes of their own. A document without a library
/// has the defaults, but in a room, which holds each brush apart, it would take the first brush that
/// someone else adds for all of them.
fn store_brushes(st: &mut DocState) {
    let mut given = Vec::new();
    for d in std::iter::once(&mut st.doc).chain(earlier(&mut st.history, &mut st.undo_group, &mut st.interaction)) {
        if !d.unknown.contains_key(vectorcraft_brush::DOC_KEY) {
            let was = Arc::as_ptr(d);
            let library = vectorcraft_brush::library(d);
            vectorcraft_brush::store(Arc::make_mut(d), &library);
            given.push((was, d.clone()));
        }
    }
    for (was, now) in &given {
        st.history.rebind_bookmarks(*was, now);
    }
}

/// Fits the rest of `st` to its document, which others' changes came into; `was` is where that
/// document was before.
fn took_in(st: &mut DocState, replica: &Replica, was: *const Document) {
    if st.doc.images.values().any(|b| b.mime == vectorcraft_doc::FILE_FONT_MIME) {
        // Type someone changed, and any whose font arrived now, is not bound to it yet.
        let _ = vectorcraft_text::FontDb::global().bind_document_file_fonts(Arc::make_mut(&mut st.doc));
    }
    replica.own_ids(&mut st.doc);
    st.history.rebind_bookmarks(was, &st.doc);
    // The redo steps parked here lack the change ([`earlier`]): they go, and leaving symbol editing is
    // a step of its own.
    st.history.symbol_edit_return = Default::default();
    if let Some(g) = &mut st.undo_group {
        g.symbol_edit_return = Default::default();
        for scope in &mut g.joined_scopes {
            scope.symbol_edit_return = Default::default();
        }
    }
    st.selection.prune(&st.doc);
    st.leave_isolation_if_gone();
    st.revision += 1;
}

/// Lets `st` give out only ids that no object of its room has had ([`Replica::own_ids`]).
fn own_ids(st: &mut DocState, replica: &Replica) {
    let was = Arc::as_ptr(&st.doc);
    replica.own_ids(&mut st.doc);
    st.history.rebind_bookmarks(was, &st.doc);
}

impl Session {
    fn room(&self, doc: u64) -> Option<&Room> {
        self.rooms.iter().find(|r| r.doc == doc)
    }

    pub(crate) fn in_room(&self, doc: u64) -> bool {
        self.room(doc).is_some()
    }

    /// Writes the active document into the empty room `link` and co-edits it from then on.
    pub fn collab_seed(&mut self, link: Link) -> Result<()> {
        let st = self.active_mut().ok_or(EngineError::NoDocument)?;
        if in_editing_mode(&st.doc) || st.interaction.is_some() {
            return Err(EngineError::Other("finish the current edit before sharing the document".into()));
        }
        store_brushes(st);
        let replica = Replica::seed(link, &st.doc).map_err(|e| refused(&e))?;
        replica.own_ids(&mut st.doc);
        let doc = st.uid;
        self.rooms.push(Room { doc, replica, read_only: false, stopped: None });
        Ok(())
    }

    /// What a room made from the active document lacks.
    pub fn collab_left_out(&self) -> Vec<String> {
        let Some(st) = self.active() else { return Vec::new() };
        let profiles = &st.doc.color_profiles;
        let own = profiles.rgb.iter().chain(&profiles.cmyk).filter(|name| vectorcraft_color::cms::profile_is_document_scoped(name));
        own.map(|name| format!("the colour profile {name} the file embeds; the shared document only names it")).collect()
    }

    /// Opens the document `link` holds and co-edits it. Returns its index in
    /// [`Session::documents`].
    pub fn collab_join(&mut self, link: Link, title: &str) -> Result<usize> {
        let (replica, document) = Replica::join(link).map_err(|e| refused(&e))?;
        let mut document = Arc::unwrap_or_clone(document);
        if document.title.is_empty() {
            document.title = title.into();
        }
        let i = self.add_document(document, None);
        if let Some(st) = self.docs.get_mut(i) {
            st.saved_doc = st.doc.clone();
            self.rooms.push(Room { doc: st.uid, replica, read_only: false, stopped: None });
        }
        Ok(i)
    }

    pub(crate) fn in_a_room(&self, doc: u64) -> bool {
        self.room(doc).is_some()
    }

    /// Why co-editing `doc` stopped; it is then read-only.
    pub fn collab_stopped(&self, doc: u64) -> Option<&str> {
        self.room(doc)?.stopped.as_deref()
    }

    pub fn collab_set_read_only(&mut self, doc: u64, read_only: bool) {
        if let Some(r) = self.rooms.iter_mut().find(|r| r.doc == doc) {
            r.read_only = read_only;
        }
    }

    /// Whether the active document is in a room that lets this person only read.
    pub fn collab_read_only(&self) -> bool {
        self.active().and_then(|s| self.room(s.uid)).is_some_and(|r| r.read_only || r.stopped.is_some())
    }

    /// Before a command: one before it, in the same frame, can have been an undo.
    pub(crate) fn collab_own_ids(&mut self) {
        let Some(st) = self.active.and_then(|i| self.docs.get_mut(i)) else { return };
        if let Some(room) = self.rooms.iter().find(|r| r.doc == st.uid && r.stopped.is_none() && !r.read_only) {
            own_ids(st, &room.replica);
        }
    }

    /// Refuses a command that edits the active document where this person only reads it.
    pub(crate) fn collab_refusal(&self, id: &str, journal: bool) -> Result<()> {
        let looks = ["select.", "view.", "window.", "prefs.", "file.", "export.", "clipboard.copy", "edit.copy"];
        if journal && self.collab_read_only() && !looks.iter().any(|l| id.starts_with(l)) {
            return Err(EngineError::Other(READ_ONLY.into()));
        }
        Ok(())
    }

    /// Where this person is in `doc`; `at` is the pointer in document coordinates.
    pub fn collab_presence(&self, doc: u64, at: Option<[f64; 2]>) -> Option<Presence> {
        self.room(doc)?;
        let st = self.docs.iter().find(|d| d.uid == doc)?;
        Some(Presence::new(at, st.selection.subjects().iter().copied()))
    }

    /// Sends what changed here and takes in what others changed, in every document in a room.
    pub fn collab_sync(&mut self) {
        let mut rooms = std::mem::take(&mut self.rooms);
        rooms.retain(|r| self.docs.iter().any(|d| d.uid == r.doc));
        self.with_script_documents(|s, script_docs| {
            for room in &mut rooms {
                if room.stopped.is_none()
                    && let Err(e) = s.sync_room(room, script_docs)
                {
                    room.stopped = Some(e.to_string());
                }
            }
        });
        self.rooms = rooms;
    }

    fn sync_room(&mut self, room: &mut Room, script_docs: &mut [DocState]) -> std::result::Result<(), Error> {
        let script = self.script_running();
        let Some(st) = self.docs.iter_mut().find(|d| d.uid == room.doc) else { return Ok(()) };
        if in_editing_mode(&st.doc) {
            return Ok(());
        }
        let busy = st.interaction.is_some() || st.undo_group.is_some() || script;
        if !busy {
            if room.read_only {
                // Past the refused commands (a drag, a panel's field): back to the room's.
                if !Arc::ptr_eq(&st.doc, room.replica.synced()) {
                    st.doc = room.replica.synced().clone();
                    st.revision += 1;
                }
            } else {
                room.replica.flush(&st.doc)?;
                own_ids(st, &room.replica);
            }
        }
        if let Some(extra) = st.history.undo.len().checked_sub(ROOM_UNDO) {
            st.history.undo.drain(..extra);
        }
        let calls = self.plugin_calling.iter_mut().flat_map(|c| c.documents_to_go_back_to());
        let mut aside: Vec<&mut DocState> = calls.chain(script_docs).filter(|d| d.uid == room.doc).collect();
        let was: Vec<_> = std::iter::once(&*st).chain(aside.iter().map(|d| &**d)).map(|d| Arc::as_ptr(&d.doc)).collect();
        let kept = aside.iter_mut().flat_map(|d| {
            let DocState { doc, history, undo_group, interaction, .. } = &mut **d;
            std::iter::once(doc).chain(earlier(history, undo_group, interaction))
        });
        let steps = earlier(&mut st.history, &mut st.undo_group, &mut st.interaction);
        if room.replica.apply(&mut st.doc, steps.chain(kept))? {
            for (d, was) in std::iter::once(st).chain(aside).zip(was) {
                took_in(d, &room.replica, was);
            }
        }
        if !busy && let Some(st) = self.document_mut(room.doc) {
            // The room keeps the document: closing it loses nothing the page has not been told of.
            st.mark_saved();
        }
        Ok(())
    }

    /// Where the document kept in step differs from the room's read afresh, for tests.
    pub fn collab_check(&self, doc: u64) -> Option<String> {
        let room = self.room(doc)?;
        let st = self.docs.iter().find(|d| d.uid == doc)?;
        match room.replica.materialize() {
            Ok(fresh) => vectorcraft_collab::difference(&fresh, &st.doc),
            Err(e) => Some(e.to_string()),
        }
    }
}
