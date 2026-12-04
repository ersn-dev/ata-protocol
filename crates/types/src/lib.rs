//! Schema-derived types and the interfaces between blocks.
//!
//! Every other crate depends on this one and nothing else in the workspace
//! (front-ends excepted). Only owned, serializable data crosses these
//! interfaces: no references, lifetimes, closures or kernel internals.

pub mod value;
