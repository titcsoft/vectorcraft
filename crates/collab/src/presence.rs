//! Presence bytes: where a person is in the document. The server relays them unread
//! (collab `spec/protocol.md` 4.3), at most 4 KiB.

use serde::{Deserialize, Serialize};
use vectorcraft_doc::NodeId;

const MAX_BYTES: usize = 4096;
/// The selected objects others see marked; a larger selection is cut here.
const MAX_SELECTED: usize = 100;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Presence {
    /// The pointer, in document coordinates; `None` while it is off the canvas.
    pub at: Option<[f64; 2]>,
    pub selected: Vec<NodeId>,
}

impl Presence {
    pub fn new(at: Option<[f64; 2]>, selected: impl IntoIterator<Item = NodeId>) -> Presence {
        Presence { at, selected: selected.into_iter().take(MAX_SELECTED).collect() }
    }

    /// Empty (no presence) for one that would not fit.
    pub fn to_bytes(&self) -> Vec<u8> {
        serde_json::to_vec(self).ok().filter(|b| b.len() <= MAX_BYTES).unwrap_or_default()
    }

    /// `None` for bytes that are not a presence this schema writes.
    pub fn from_bytes(bytes: &[u8]) -> Option<Presence> {
        if bytes.len() > MAX_BYTES {
            return None;
        }
        let p: Presence = serde_json::from_slice(bytes).ok()?;
        (p.at.is_none_or(|[x, y]| x.is_finite() && y.is_finite()) && p.selected.len() <= MAX_SELECTED).then_some(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presence_survives_its_bytes_and_garbage_reads_as_none() {
        let p = Presence::new(Some([1.5, -2.0]), [NodeId(7)]);
        assert_eq!(Presence::from_bytes(&p.to_bytes()), Some(p));
        assert_eq!(Presence::from_bytes(b"{"), None);
        assert_eq!(Presence::from_bytes(&vec![b' '; MAX_BYTES + 1]), None);
    }
}
