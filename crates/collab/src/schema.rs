//! Where a document lives in the Loro document (schema [`SCHEMA`]).
//!
//! Every container is a root map, so two replicas that write the same one concurrently merge.
//! Each entry holds text and the last writer of an entry wins, so two people who change different
//! objects, or move one object in the stack and recolour it, both keep their change. Two people
//! who change the same object at once do not: the text of one text object is one entry.
//!
//! | Root | Holds |
//! | --- | --- |
//! | `meta` | `schema` (this number), and `format`, the format of the file the room was seeded from |
//! | `node` | object id → the object as JSON, without its children |
//! | `place` | object id → `<parent id> <place>` ([`crate::order`]); the parent of a top-level layer is `0` |
//! | `field` | every other part of the document by its name in the saved file, as JSON; what a list or map holds has entries of its own ([`crate::parts`]), so has an entry of `images` (`images/<key>`) |
//!
//! The bytes of a picture are not in the document but in the room's media store. Its entry names
//! them: `sha256` is their hash in hex, and `proxy` that of the preview a linked picture has. Entries
//! of `images` are only ever added: someone else can use a picture that an undo or a deletion takes
//! out of one person's document. A save leaves out those that no object uses.
//!
//! An object exists while it has an entry in both `node` and `place`. A deleted object's place stays,
//! so that what someone put into it at the same moment goes where it was. An entry that does not
//! read is passed over.
//!
//! A replica gives new objects ids from a lane of its own ([`lane`]), so two people who draw at
//! once never use one id for two objects.

/// The CRDT schema version. A room written with another number is not opened.
///
/// It also rises when `vectorcraft_doc::FORMAT_VERSION` gives a stored value another meaning,
/// because only the opening of a file migrates one. Schema 3 is format 4, in which a Pucker &
/// Bloat amount bends a path twice as far as before. Schema 4 gives each item of a list, such as a
/// swatch or an artboard, an entry of its own.
pub const SCHEMA: u32 = 4;

const _: () = assert!(vectorcraft_doc::FORMAT_VERSION == 4, "does a value in a room mean something else now? Then SCHEMA rises too");

pub(crate) const META: &str = "meta";
pub(crate) const SCHEMA_KEY: &str = "schema";
pub(crate) const FORMAT_KEY: &str = "format";
pub(crate) const NODE: &str = "node";
pub(crate) const PLACE: &str = "place";
pub(crate) const FIELD: &str = "field";

/// Parts of the saved form that are not `field`s: the tree has maps of its own, and each person
/// has their own id counter.
pub(crate) const NOT_FIELDS: [&str; 2] = ["layers", "next_id"];
/// Fields each person keeps for themselves: how they look at the document, not what it is.
pub(crate) const OWN_FIELDS: [&str; 5] = ["last_view", "layers_open", "transparency_grid", "export_settings", "pattern_edit"];
/// Entries of `unknown` each person keeps: the current brush and symbol.
pub(crate) const OWN_UNKNOWN: [&str; 2] = ["currentBrush", "currentSymbol"];
/// What a file holds that VectorCraft keeps by a name of its own, or does not know.
pub(crate) const UNKNOWN: &str = "unknown";
pub(crate) const IMAGES: &str = "images";

pub(crate) const ARTBOARDS: &str = "artboards";
/// Fields a document does not read without.
pub(crate) const REQUIRED: [&str; 2] = ["version", ARTBOARDS];

const LANE: u64 = 1 << 32;

/// The first id of a replica's own lane. A lane holds 2^32 ids and there are 2^20 of them, all
/// under 2^53 and above what a file's own ids reach.
pub(crate) fn lane(peer: u64) -> u64 {
    (peer % ((1 << 20) - 1) + 1) * LANE
}

/// Whether `id` is of the lane that starts at `first`.
pub(crate) fn in_lane(first: u64, id: u64) -> bool {
    (first..first + LANE).contains(&id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lane_is_above_a_files_ids_and_under_what_json_numbers_hold() {
        for peer in [0, 1, 12345, u64::MAX] {
            let first = lane(peer);
            assert!(first >= 1 << 32);
            assert!(first + LANE <= 1 << 53);
            assert!(in_lane(first, first) && !in_lane(first, first + LANE));
        }
    }
}
