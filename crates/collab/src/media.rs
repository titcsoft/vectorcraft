//! The bytes of a document's pictures (and of the fonts and placed files it keeps the same way),
//! which the room keeps apart from its document, in the server's media store by sha256. The
//! document holds their hashes. A replica hands its host the bytes it wrote a hash for
//! ([`crate::Link::take_media`]), and asks it for those of hashes it read
//! ([`crate::Link::missing_media`], [`crate::Link::put_media`]).
//!
//! While its bytes are missing a picture holds empty ones of its own, by whose address its hash is
//! known: so it is written back under its hash wherever it is copied to.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Weak};

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use vectorcraft_doc::{Document, ImageBlob};

/// The hash of a picture's bytes, and of the preview a linked one has, in its entry.
const BYTES: &str = "sha256";
const PROXY: &str = "proxy";

type Bytes = Arc<Vec<u8>>;

#[derive(Default)]
pub(crate) struct Media {
    /// The bytes that are here, by hash.
    here: HashMap<String, Bytes>,
    /// Hashes whose bytes the room's media store has, or gets from the outbox.
    shared: HashSet<String>,
    outbox: Vec<String>,
    /// What stands in for the bytes that are missing, by hash.
    missing: BTreeMap<String, Bytes>,
    /// The hashes of bytes by their address. A `Weak` keeps an address from being used again.
    known: HashMap<usize, (Weak<Vec<u8>>, String)>,
    /// How many of `known` were in use when it was last cleared.
    in_use: usize,
    arrived: bool,
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

fn is_hash(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The hashes `entry`, the entry of a picture, names.
fn hashes(entry: &Map<String, Value>) -> impl Iterator<Item = &str> {
    [BYTES, PROXY].into_iter().filter_map(|k| entry.get(k)?.as_str()).filter(|h| is_hash(h))
}

impl Media {
    fn learn(&mut self, bytes: &Bytes, hash: &str) {
        if self.known.len() > 2 * self.in_use + 64 {
            self.known.retain(|_, (b, _)| b.strong_count() > 0);
            self.in_use = self.known.len();
        }
        self.known.insert(Arc::as_ptr(bytes).addr(), (Arc::downgrade(bytes), hash.to_string()));
    }

    fn known(&self, bytes: &Bytes) -> Option<&String> {
        self.known.get(&Arc::as_ptr(bytes).addr()).map(|(_, hash)| hash)
    }

    /// The hash of `bytes`; `None` for empty ones that stand in for none.
    fn hash(&mut self, bytes: &Bytes) -> Option<String> {
        if let Some(hash) = self.known(bytes) {
            return Some(hash.clone());
        }
        if bytes.is_empty() {
            return None;
        }
        let hash = sha256_hex(bytes);
        self.learn(bytes, &hash);
        self.here.entry(hash.clone()).or_insert_with(|| bytes.clone());
        if self.missing.remove(&hash).is_some() {
            // This person has the file whose bytes nobody could give.
            self.arrived = true;
            self.offer(&hash);
        }
        Some(hash)
    }

    /// Adds to `entry`, the entry of `blob`, the hashes of its bytes.
    pub fn name(&mut self, entry: &mut Map<String, Value>, blob: &ImageBlob) {
        for (key, bytes) in [(BYTES, Some(&blob.bytes)), (PROXY, blob.proxy.as_ref())] {
            if let Some(hash) = bytes.and_then(|b| self.hash(b)) {
                entry.insert(key.into(), hash.into());
            }
        }
    }

    /// The bytes `hash` names, or what stands in for them.
    fn bytes(&mut self, hash: &str) -> Bytes {
        if let Some(bytes) = self.here.get(hash).or_else(|| self.missing.get(hash)) {
            return bytes.clone();
        }
        let stand_in = Bytes::default();
        self.learn(&stand_in, hash);
        self.missing.insert(hash.to_string(), stand_in.clone());
        stand_in
    }

    /// Gives `blob`, read from `entry`, its bytes.
    pub fn give(&mut self, blob: &mut ImageBlob, entry: &Value) {
        let mut named = |key: &str| Some(self.bytes(entry.get(key)?.as_str().filter(|h| is_hash(h))?));
        if let Some(bytes) = named(BYTES) {
            blob.bytes = bytes;
        }
        blob.proxy = named(PROXY);
    }

    fn offer(&mut self, hash: &str) {
        if self.here.contains_key(hash) && self.shared.insert(hash.to_string()) {
            self.outbox.push(hash.to_string());
        }
    }

    /// `entry` was written: what it names is for the room's media store.
    pub fn share(&mut self, entry: &str) {
        let Ok(Value::Object(entry)) = serde_json::from_str(entry) else { return };
        for hash in hashes(&entry) {
            self.offer(hash);
        }
    }

    pub fn take_outbox(&mut self) -> Vec<(String, Bytes)> {
        let hashes = std::mem::take(&mut self.outbox);
        hashes.into_iter().filter_map(|h| Some((h.clone(), self.here.get(&h)?.clone()))).collect()
    }

    pub fn missing(&self) -> Vec<String> {
        self.missing.keys().cloned().collect()
    }

    /// The hashes `blobs` name whose bytes are missing.
    pub fn missing_in<'a>(&self, blobs: impl Iterator<Item = &'a ImageBlob>) -> Vec<String> {
        let bytes = blobs.flat_map(|b| std::iter::once(&b.bytes).chain(&b.proxy)).filter(|b| b.is_empty());
        let hashes: BTreeSet<&String> = bytes.filter_map(|b| self.known(b)).filter(|h| self.missing.contains_key(*h)).collect();
        hashes.into_iter().cloned().collect()
    }

    pub fn put(&mut self, hash: &str, bytes: Vec<u8>) -> bool {
        if !self.here.contains_key(hash) {
            if sha256_hex(&bytes) != hash {
                return false;
            }
            let bytes = Arc::new(bytes);
            self.learn(&bytes, hash);
            self.here.insert(hash.to_string(), bytes);
        }
        self.shared.insert(hash.to_string());
        self.arrived |= self.missing.remove(hash).is_some();
        true
    }

    /// The bytes that are here now for `bytes`, which stand in for them.
    fn come(&self, bytes: &Bytes) -> Option<&Bytes> {
        if bytes.is_empty() { self.here.get(self.known(bytes)?) } else { None }
    }

    /// Notes that `d` has a picture whose bytes are here and not in it, such as one copied while
    /// they were missing.
    pub fn look(&mut self, d: &Document) {
        self.arrived |= d.images.values().any(|b| std::iter::once(&b.bytes).chain(&b.proxy).any(|b| self.come(b).is_some()));
    }

    pub fn take_arrived(&mut self) -> bool {
        std::mem::take(&mut self.arrived)
    }

    /// Puts the bytes that are here into the pictures of `d` that lack them.
    pub fn fill(&self, d: &mut Document) {
        for blob in d.images.values_mut() {
            for bytes in std::iter::once(&mut blob.bytes).chain(&mut blob.proxy) {
                if let Some(come) = self.come(bytes) {
                    *bytes = come.clone();
                }
            }
        }
    }
}

/// Whether `new` names no bytes though `old`, another entry of the same picture, does.
pub(crate) fn lost_its_bytes(old: &str, new: &str) -> bool {
    let named = |entry: &str| matches!(serde_json::from_str(entry), Ok(Value::Object(e)) if hashes(&e).next().is_some());
    named(old) && !named(new)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(media: &mut Media, blob: &ImageBlob) -> Value {
        let mut entry = Map::from_iter([("mime".to_string(), Value::from("image/png"))]);
        media.name(&mut entry, blob);
        Value::Object(entry)
    }

    #[test]
    fn a_picture_goes_to_the_document_as_its_hash_and_comes_back_once_its_bytes_do() {
        let picture = ImageBlob::new("image/png", vec![1, 2, 3]);
        let mut writer = Media::default();
        let written = entry(&mut writer, &picture);
        assert!(writer.take_outbox().is_empty(), "nothing is sent before its entry is written");
        writer.share(&written.to_string());
        let sent = writer.take_outbox();
        assert_eq!((sent.len(), sent[0].1.as_slice()), (1, [1, 2, 3].as_slice()));
        writer.share(&written.to_string());
        assert!(writer.take_outbox().is_empty(), "and only once");

        let mut reader = Media::default();
        let mut d = Document::new(1.0, 1.0);
        let mut blob = ImageBlob::new("image/png", Vec::new());
        reader.give(&mut blob, &written);
        d.images.insert("a".into(), blob.clone());
        d.images.insert("copy".into(), blob);
        assert_eq!(reader.missing(), [sent[0].0.clone()]);
        assert_eq!(entry(&mut reader, &d.images["copy"]), written, "a waiting picture writes its hash back");
        reader.share(&written.to_string());
        assert!(reader.take_outbox().is_empty(), "and has no bytes to hand out");
        assert!(!reader.put(&sent[0].0, vec![9]), "bytes that aren't the hash's are refused");
        assert!(reader.put(&sent[0].0, vec![1, 2, 3]));
        assert!(reader.take_arrived() && !reader.take_arrived() && reader.missing().is_empty());
        reader.fill(&mut d);
        assert!(d.images.values().all(|b| b.bytes.as_slice() == [1, 2, 3]));
    }

    #[test]
    fn a_linked_picture_keeps_its_preview_and_whether_it_shows_that() {
        let mut linked = ImageBlob::new("image/png", vec![1; 50]);
        linked.proxy = Some(Arc::new(vec![2; 5]));
        let mut unread = linked.clone();
        unread.bytes = unread.proxy.clone().unwrap_or_default();
        for blob in [linked, unread] {
            let mut media = Media::default();
            let written = entry(&mut media, &blob);
            let mut back = ImageBlob::new("image/png", Vec::new());
            media.give(&mut back, &written);
            assert!(back == blob && back.is_proxy() == blob.is_proxy());
        }
    }

    #[test]
    fn what_is_no_hash_names_nothing() {
        let mut media = Media::default();
        for hash in ["", "../../etc", &"A".repeat(64), &"a".repeat(63)] {
            let mut blob = ImageBlob::new("image/png", Vec::new());
            media.give(&mut blob, &serde_json::json!({"mime": "image/png", "sha256": hash, "proxy": 5}));
            assert!(blob.bytes.is_empty() && blob.proxy.is_none());
        }
        assert!(media.missing().is_empty());
    }
}
