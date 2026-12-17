//! Schema-derived types and the interfaces between blocks.
//!
//! Every other crate depends on this one and nothing else in the workspace
//! (front-ends excepted). Only owned, serializable data crosses these
//! interfaces: no references, lifetimes, closures or kernel internals.

pub mod api;
pub mod baseline;
mod canonical;
pub mod compare;
pub mod confidence;
pub mod contract;
pub mod idl;
pub mod json;
pub mod policy;
pub mod scenario;
pub mod sealed;
pub mod sides;
pub mod state;
pub mod value;

pub use sealed::{BaselineKind, REVEALED_BATCH_SCHEMA, RevealedBatch, SealedEntry, SealedPool};
