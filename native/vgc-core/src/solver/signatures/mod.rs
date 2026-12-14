//! Binary solver signatures: HP monotonicity, PP templates, box outcomes and
//! protect-streak contraction.

pub mod analyzer;
pub(crate) mod analyzer_hp;
mod axis;
pub(crate) mod box_format;
pub mod box_outcome;
mod box_split;
pub mod keys;
pub(crate) mod pp;
pub mod protect_info;
pub(crate) mod protect_methods;
mod tail;
pub(crate) mod terrain_inert;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_box_split;
#[cfg(test)]
mod tests_storage;
#[cfg(test)]
mod tests_support;

pub use analyzer::{AxisMonoMode, MonotoneAnalyzer};
pub use box_format::{format_step_outcomes, format_step_outcomes_owned};
pub use box_outcome::{
    compute_faint_mask, MonotoneBoxData, MultiHpAxis, SolverTransitionOutcome, SplitTarget,
    ViolatedSide, ViolationInfo,
};
pub use keys::{
    canonical_masked_state, canonical_masked_state_into, JointGroupKey, JointMonoPpSignature,
    MonotoneKind, MonotoneSignature, PpSignature,
};
pub use protect_info::{
    protect_contraction_info, ProtectContractionInfo, ProtectOutcomeInspection,
};
