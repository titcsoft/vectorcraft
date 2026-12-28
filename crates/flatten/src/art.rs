//! Small helpers that the flattening shares with the engine's commands.

use std::sync::Arc;

use vectorcraft_doc::{Node, NodeId, NodeKind, TRACE_NAME};

// ---------- Rasterize / Crop ----------

pub const MAX_PIXELS: f64 = 64.0e6;

/// A copy of `doc` whose only content is `nodes` (paint order), for offscreen rendering.
pub fn isolated_doc(doc: &vectorcraft_doc::Document, nodes: Vec<Node>) -> vectorcraft_doc::Document {
    let mut tmp = doc.clone();
    let mut layer = Node::layer(NodeId(u64::MAX), "raster", vectorcraft_doc::LayerColor::Preset(0));
    if let Some(ch) = layer.children_mut() {
        *ch = nodes.into_iter().map(Arc::new).collect();
    }
    tmp.layers = vec![Arc::new(layer)];
    tmp
}

/// Keeps `blob`, a picture a command made, in `d` and returns its key. The key comes from the bytes:
/// two people in a room who each make one before they see the other's would count to the same number.
pub fn add_made_image(d: &mut vectorcraft_doc::Document, stem: &str, blob: vectorcraft_doc::ImageBlob) -> String {
    let key = format!("{stem}-{}", blob.content_key());
    d.keep_image(&key, || blob);
    key
}

// ---------- Image Trace ----------

pub fn is_trace_group(n: &Node) -> bool {
    matches!(n.kind, NodeKind::Group { clip: false, .. })
        && n.name.as_deref() == Some(TRACE_NAME)
        && n.children().is_some_and(|c| c.first().is_some_and(|i| matches!(i.kind, NodeKind::Image(_))))
}

/// The error of an edit that would nest objects deeper than [`vectorcraft_doc::MAX_DEPTH`].
pub const TOO_DEEP: &str = "objects can't be nested more than 32 deep";
