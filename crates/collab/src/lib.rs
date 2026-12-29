//! Real-time co-editing of a VectorCraft document.
//!
//! A [`Replica`] keeps the document beside a Loro CRDT document that holds the same thing
//! ([`schema`]): it writes what this person changed since it last looked and applies what others
//! wrote. The byte side ([`Link`]) is the engine half of the binding collab asks for
//! (`spec/protocol.md` section 9 of the collab repository); [`Presence`] is where a person is.
#![doc(test(attr(deny(unsafe_code))))]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

mod link;
mod media;
mod order;
mod parts;
mod presence;
mod replica;
pub mod schema;
mod tree;

pub use link::{Error, Link};
pub use presence::Presence;
pub use replica::{Replica, difference};
pub use schema::SCHEMA;
