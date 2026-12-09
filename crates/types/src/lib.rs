//! Schema-derived types and the interfaces between blocks.
//!
//! Every other crate depends on this one and nothing else in the workspace
//! (front-ends excepted). Only owned, serializable data crosses these
//! interfaces: no references, lifetimes, closures or kernel internals.

pub mod api;
pub mod baseline;
pub mod compare;
pub mod contract;
pub mod idl;
pub mod json;
pub mod policy;
pub mod protocol;
pub mod scenario;
pub mod state;
pub mod value;
