//! State machine and invariants.
//!
//! The only writer of migration state; the only place a unit becomes
//! `verified` (via the gate event). Knows no source or target language.
