//! Schema-derived types and the interfaces between blocks. Every other crate depends on this one;
//! only owned, serializable data crosses these interfaces (no references, closures or kernel
//! internals).
//! - `api`: kernel API requests, responses and error codes. `state`/`log`: session, events, signed log.
//! - `scenario`, `value`, `idl`: scenarios and observations, core values, interface descriptions.
//! - `contract`, `compare`, `policy`: migration contracts, comparison reports, gate policies.
//! - `baseline`, `sealed`, `independence`: baseline sets, sealed scenario batches, independence summaries.
//! - `decisions`: decision modes and the report of who accepted what.
//! - `sides`: the interfaces the host implements. `json`: strict JSON, canonical form, digests.

pub mod api;
pub mod baseline;
pub mod compare;
pub mod contract;
pub mod decisions;
pub mod idl;
pub mod independence;
pub mod json;
mod log;
pub mod policy;
pub mod scenario;
pub mod sealed;
pub mod sides;
pub mod state;
pub mod value;

pub use sealed::{
    BaselineKind, REVEALED_BATCH_SCHEMA, RevealedBatch, SealedBatch, SealedEntry, SealedStore,
};
