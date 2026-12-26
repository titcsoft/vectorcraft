//! Real-time co-editing: VectorCraft's engine binding (collab `spec/protocol.md` section 9) for a
//! hosting page that runs the collab SDK. The page implements the SDK's binding by dispatching
//! these `CustomEvent`s on the canvas, and VectorCraft answers in the same `detail` object before
//! `dispatchEvent` returns (`detail.error` holds why a request failed). Bytes are `Uint8Array`s.
//!
//! | Event (page to VectorCraft) | `detail` in | `detail` out |
//! | --- | --- | --- |
//! | `vectorcraft:collab-schema` | | `schema`, the CRDT schema |
//! | `vectorcraft:collab-version` | | `bytes`, the document's version vector (empty before any) |
//! | `vectorcraft:collab-seed` | | starts the room from the open document (one page per room) |
//! | `vectorcraft:collab-load` | `bytes`, `title`? | a `joined` payload; the first opens the room's document |
//! | `vectorcraft:collab-import` | `bytes` | a remote update (opens the room's document the first time too) |
//! | `vectorcraft:collab-take` | | `bytes`, this page's changes not taken yet, or `null` |
//! | `vectorcraft:collab-presence` | | `bytes`, where this person is |
//! | `vectorcraft:collab-peer` | `peer`, `name`, `color`, `bytes` | another person's presence; empty `bytes` clears it |
//! | `vectorcraft:collab-read-only` | `on` | read permission, a schema mismatch or a closed room |
//!
//! | `vectorcraft:collab-media-take` | | `items`, `{sha256, bytes}` for each picture to upload |
//! | `vectorcraft:collab-media-missing` | | `hashes`, the bytes the room names that this page lacks |
//! | `vectorcraft:collab-media-put` | `sha256`, `bytes` | those bytes, refused when they don't hash to `sha256` |
//!
//! Pictures, and the fonts and placed files a document keeps, never travel in it, only their
//! SHA-256 (the binding's `attachMedia`: the page uploads and downloads them through the room's
//! media API).
//!
//! VectorCraft dispatches `vectorcraft:collab-local` when `take` would return something,
//! `vectorcraft:collab-media` when there are such bytes to upload or to download,
//! `vectorcraft:collab-presence-change` when this person moved, and `vectorcraft:collab-stopped`
//! (`detail.reason`) when the room could not be started or opened, or co-editing stopped (an
//! update it could not take, or another schema). Seeding, opening and
//! applying run at VectorCraft's next frame; the bytes calls read the document directly. Other
//! people's pointers and selected objects are drawn in their colour with their name.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use craft_web_host::web::copy_bytes;
use vectorcraft_engine::collab::{Link, Presence, SCHEMA};
use vectorcraft_ui_egui::VectorcraftApp;
use vectorcraft_ui_egui::canvas::peers::PeerCursor;
use wasm_bindgen::JsCast as _;
use wasm_bindgen::JsValue;
use wasm_bindgen::closure::Closure;

/// The largest update or snapshot taken from the page, refused before it is copied.
const MAX_BYTES: usize = 512 << 20;

const MAX_PRESENCE_BYTES: usize = 4096;

const ROOM_TITLE: &str = "Shared document";

type Handler = fn(&mut State, &JsValue) -> Result<(), String>;

const REQUESTS: [(&str, Handler); 12] = [
    ("vectorcraft:collab-schema", schema),
    ("vectorcraft:collab-version", version),
    ("vectorcraft:collab-seed", seed),
    ("vectorcraft:collab-load", import),
    ("vectorcraft:collab-import", import),
    ("vectorcraft:collab-take", take),
    ("vectorcraft:collab-presence", presence),
    ("vectorcraft:collab-peer", peer),
    ("vectorcraft:collab-read-only", read_only),
    ("vectorcraft:collab-media-take", media_take),
    ("vectorcraft:collab-media-missing", media_missing),
    ("vectorcraft:collab-media-put", media_put),
];

const LOCAL: &str = "vectorcraft:collab-local";
const PRESENCE_CHANGE: &str = "vectorcraft:collab-presence-change";
const STOPPED: &str = "vectorcraft:collab-stopped";
const MEDIA: &str = "vectorcraft:collab-media";

const MAX_MEDIA_BYTES: usize = 64 << 20;

#[derive(Default)]
struct State {
    link: Option<Link>,
    open: Option<Open>,
    doc: Option<u64>,
    read_only: bool,
    read_only_shown: Option<bool>,
    presence: Vec<u8>,
    peers: BTreeMap<u64, Peer>,
    told_local: bool,
    told_stopped: bool,
    uploads: Vec<(String, std::sync::Arc<Vec<u8>>)>,
    missing: Vec<String>,
}

enum Open {
    Seed,
    Join(String),
}

struct Peer {
    name: String,
    color: Option<egui::Color32>,
    at: Presence,
}

/// The page's room, as VectorCraft takes part in it.
pub struct Room {
    state: Rc<RefCell<State>>,
    target: RefCell<web_sys::EventTarget>,
}

impl Room {
    /// Answers the page's binding calls on `canvas` for the life of the page.
    pub fn listen(canvas: &web_sys::HtmlCanvasElement, ctx: &egui::Context) -> Room {
        let room = Room { state: Rc::default(), target: RefCell::new(canvas.clone().into()) };
        room.listen_on(canvas, ctx);
        room
    }

    /// The same on the canvas that takes the first one's place when the page lost its graphics.
    pub fn listen_on(&self, canvas: &web_sys::HtmlCanvasElement, ctx: &egui::Context) {
        let target: web_sys::EventTarget = canvas.clone().into();
        self.target.replace(target.clone());
        for (name, handler) in REQUESTS {
            let state = self.state.clone();
            let ctx = ctx.clone();
            let on = Closure::<dyn Fn(web_sys::CustomEvent)>::new(move |event: web_sys::CustomEvent| {
                let detail = event.detail();
                let answer = match state.try_borrow_mut() {
                    Ok(mut s) => handler(&mut s, &detail),
                    Err(_) => Err("VectorCraft is busy; try again".to_string()),
                };
                match answer {
                    Ok(()) => ctx.request_repaint(),
                    Err(e) => {
                        log::warn!("{name}: {e}");
                        let _ = put(&detail, "error", &JsValue::from_str(&e));
                    }
                }
            });
            if target.add_event_listener_with_callback(name, on.as_ref().unchecked_ref()).is_ok() {
                on.forget();
            }
        }
    }

    /// Opens what the page asked for, takes in what arrived, and tells the page what changed.
    /// Runs every frame, after the app's own: a command flushes its edit into the document as it
    /// runs, so the page hears of it in the same frame.
    pub fn frame(&self, app: &mut VectorcraftApp) {
        let tell = match self.state.try_borrow_mut() {
            Ok(mut s) => s.frame(app),
            Err(_) => return,
        };
        let target = self.target.borrow().clone();
        for (name, detail) in tell {
            if let Err(e) = dispatch(&target, name, &detail) {
                log::warn!("{name}: {e}");
            }
        }
    }
}

impl State {
    fn frame(&mut self, app: &mut VectorcraftApp) -> Vec<(&'static str, JsValue)> {
        let mut tell = Vec::new();
        if let (Some(open), Some(link)) = (self.open.take(), self.link.clone()) {
            let session = &mut app.session;
            let opened = match open {
                Open::Seed => session.collab_seed(link).map(|_| session.active().map(|d| d.uid)),
                Open::Join(title) => session.collab_join(link, &title).map(|i| session.documents().get(i).map(|d| d.uid)),
            };
            match opened {
                Ok(doc) => self.doc = doc,
                Err(e) => tell.push((STOPPED, reason(&e.to_string()))),
            }
        }
        let Some(doc) = self.doc else { return tell };
        let session = &mut app.session;
        if self.read_only_shown != Some(self.read_only) {
            session.collab_set_read_only(doc, self.read_only);
            self.read_only_shown = Some(self.read_only);
        }
        session.collab_sync();
        if let Some(why) = session.collab_stopped(doc)
            && !self.told_stopped
        {
            self.told_stopped = true;
            tell.push((STOPPED, reason(why)));
        }
        if !self.told_local && self.link.as_ref().is_some_and(Link::has_local) {
            self.told_local = true;
            tell.push((LOCAL, JsValue::NULL));
        }
        if let Some(link) = &self.link {
            let taken = link.take_media();
            let missing = link.missing_media();
            if !taken.is_empty() || (missing != self.missing && !missing.is_empty()) {
                tell.push((MEDIA, JsValue::NULL));
            }
            self.uploads.extend(taken);
            self.missing = missing;
        }
        let at = app.hover_doc.map(|p| [p.x, p.y]);
        let here = app.session.collab_presence(doc, at).map(|p| p.to_bytes()).unwrap_or_default();
        if here != self.presence {
            self.presence = here;
            tell.push((PRESENCE_CHANGE, JsValue::NULL));
        }
        app.peer_cursors = self
            .peers
            .values()
            .map(|p| PeerCursor { doc, at: p.at.at, selected: p.at.selected.clone(), name: p.name.clone(), color: p.color })
            .collect();
        tell
    }
}

fn schema(_: &mut State, detail: &JsValue) -> Result<(), String> {
    put(detail, "schema", &JsValue::from(SCHEMA))
}

fn version(s: &mut State, detail: &JsValue) -> Result<(), String> {
    let version = s.link.as_ref().map(Link::version).unwrap_or_default();
    put(detail, "bytes", &js_sys::Uint8Array::from(version.as_slice()))
}

fn seed(s: &mut State, _: &JsValue) -> Result<(), String> {
    if s.link.is_some() {
        return Err("VectorCraft is already in a room".into());
    }
    s.link = Some(Link::new());
    s.open = Some(Open::Seed);
    Ok(())
}

fn import(s: &mut State, detail: &JsValue) -> Result<(), String> {
    let bytes = bytes(detail, MAX_BYTES)?;
    if let Some(link) = &s.link {
        return link.import(&bytes).map_err(|e| e.to_string());
    }
    let link = Link::new();
    link.import(&bytes).map_err(|e| e.to_string())?;
    let title = get(detail, "title").as_string().filter(|t| !t.trim().is_empty()).unwrap_or_else(|| ROOM_TITLE.into());
    s.link = Some(link);
    s.open = Some(Open::Join(title));
    Ok(())
}

fn take(s: &mut State, detail: &JsValue) -> Result<(), String> {
    s.told_local = false;
    let taken = s.link.as_ref().and_then(Link::take_local);
    put(detail, "bytes", &taken.map_or(JsValue::NULL, |b| js_sys::Uint8Array::from(b.as_slice()).into()))
}

fn presence(s: &mut State, detail: &JsValue) -> Result<(), String> {
    put(detail, "bytes", &js_sys::Uint8Array::from(s.presence.as_slice()))
}

fn peer(s: &mut State, detail: &JsValue) -> Result<(), String> {
    let id = get(detail, "peer").as_f64().filter(|p| p.is_finite() && *p >= 0.0).ok_or("detail.peer is not a peer number")? as u64;
    let data = bytes(detail, MAX_PRESENCE_BYTES)?;
    if data.is_empty() {
        s.peers.remove(&id);
        return Ok(());
    }
    let at = Presence::from_bytes(&data).ok_or("detail.bytes is not VectorCraft presence")?;
    let name = get(detail, "name").as_string().unwrap_or_default().chars().take(64).collect();
    let color = get(detail, "color").as_string().and_then(|c| colour(&c));
    s.peers.insert(id, Peer { name, color, at });
    Ok(())
}

fn read_only(s: &mut State, detail: &JsValue) -> Result<(), String> {
    s.read_only = get(detail, "on").as_bool().ok_or("detail.on is not true or false")?;
    Ok(())
}

fn media_take(s: &mut State, detail: &JsValue) -> Result<(), String> {
    let items = js_sys::Array::new();
    for (hash, bytes) in std::mem::take(&mut s.uploads) {
        let item = js_sys::Object::new();
        put(&item, "sha256", &JsValue::from_str(&hash))?;
        put(&item, "bytes", &js_sys::Uint8Array::from(bytes.as_slice()))?;
        items.push(&item);
    }
    put(detail, "items", &items)
}

fn media_missing(s: &mut State, detail: &JsValue) -> Result<(), String> {
    let hashes: js_sys::Array = s.missing.iter().map(|h| JsValue::from_str(h)).collect();
    put(detail, "hashes", &hashes)
}

fn media_put(s: &mut State, detail: &JsValue) -> Result<(), String> {
    let hash = get(detail, "sha256").as_string().ok_or("detail.sha256 is not a string")?;
    let bytes = bytes(detail, MAX_MEDIA_BYTES)?;
    let link = s.link.as_ref().ok_or("VectorCraft is not in a room")?;
    if !link.put_media(&hash, bytes) {
        return Err(format!("the bytes don't hash to {hash}"));
    }
    Ok(())
}

fn colour(text: &str) -> Option<egui::Color32> {
    let hex = text.strip_prefix('#').filter(|h| h.len() == 6 && h.is_ascii())?;
    let channel = |i: usize| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok();
    Some(egui::Color32::from_rgb(channel(0)?, channel(2)?, channel(4)?))
}

fn reason(why: &str) -> JsValue {
    let detail = js_sys::Object::new();
    let _ = js_sys::Reflect::set(&detail, &JsValue::from_str("reason"), &JsValue::from_str(why));
    detail.into()
}

fn get(detail: &JsValue, key: &str) -> JsValue {
    if detail.is_object() { js_sys::Reflect::get(detail, &JsValue::from_str(key)).unwrap_or(JsValue::UNDEFINED) } else { JsValue::UNDEFINED }
}

fn put(detail: &JsValue, key: &str, value: &JsValue) -> Result<(), String> {
    if !detail.is_object() {
        return Err("the event has no detail object to answer in".into());
    }
    js_sys::Reflect::set(detail, &JsValue::from_str(key), value).map(drop).map_err(|e| format!("{e:?}"))
}

fn bytes(detail: &JsValue, limit: usize) -> Result<Vec<u8>, String> {
    let bytes = get(detail, "bytes").dyn_into::<js_sys::Uint8Array>().map_err(|_| "detail.bytes is not a Uint8Array".to_string())?;
    copy_bytes(&bytes, limit).map_err(|e| format!("{e:?}"))
}

fn dispatch(target: &web_sys::EventTarget, name: &str, detail: &JsValue) -> Result<(), String> {
    let js = |e: JsValue| format!("{e:?}");
    let init = web_sys::CustomEventInit::new();
    init.set_detail(detail);
    let event = web_sys::CustomEvent::new_with_event_init_dict(name, &init).map_err(js)?;
    target.dispatch_event(&event).map(drop).map_err(js)
}
