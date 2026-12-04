//! Comparison reports (ADR-020).

use crate::trace::{Observed, Trace};

/// The outcome of one case.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Observed equals recorded.
    Match,
    /// They differ.
    Mismatch,
    /// They differ, and an approved accept covers exactly this difference.
    Accepted,
}

/// What kind of difference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffKind {
    /// Different core types.
    Type,
    /// Same type, different value.
    Value,
    /// Present in the recording, absent in the observation.
    Missing,
    /// Absent in the recording, present in the observation.
    Extra,
    /// Positional lists of different lengths.
    Length,
    /// Different error kinds, or a value against an error.
    ErrorKind,
    /// Different error messages.
    Message,
}

/// One difference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diff {
    /// Where, e.g. `$.result.ok[2]`.
    pub path: String,
    /// What kind.
    pub kind: DiffKind,
    /// Recorded detail as canonical JSON text, when supplied.
    pub expected: Option<String>,
    /// Observed detail as canonical JSON text, when supplied.
    pub actual: Option<String>,
}

/// One case's result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaseReport {
    /// The case id.
    pub case_id: String,
    /// Its status.
    pub status: Status,
    /// Differences; empty for a match.
    pub diffs: Vec<Diff>,
}

/// An approved, signature-valid accept the kernel hands to the comparator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Acceptance {
    /// The case it covers.
    pub case_id: String,
    /// Digest of the accepted actual observation.
    pub observation_digest: String,
}

/// Everything one comparison needs.
#[derive(Debug, Clone)]
pub struct CompareRequest {
    /// The baseline.
    pub trace: Trace,
    /// [`Observed`] entries in runner order.
    pub observed: Vec<Observed>,
    /// Accepts for this unit and this baseline.
    pub accepted: Vec<Acceptance>,
}

/// The comparison of a whole trace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompareReport {
    /// One report per baseline case, in trace order.
    pub cases: Vec<CaseReport>,
    /// Observed ids not used to compare a case: unknown ids and repeats after the first,
    /// in runner order.
    pub unexpected: Vec<String>,
    /// Distinct case ids with an accept whose case now matches, in trace order. Informational
    /// only; these accepts neither cover mismatches nor block a gate.
    pub stale_accepts: Vec<String>,
}

/// Compares observations against a baseline.
pub trait Comparator {
    /// Compare a whole trace.
    fn compare(&self, request: CompareRequest) -> CompareReport;
}
