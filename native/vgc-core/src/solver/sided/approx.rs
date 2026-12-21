//! Reusable epsilon-delta contract types for approximate search.
//!
//! This module does not run a game search. It validates the global statistical
//! budget and provides intervals for caller-supplied bounded observations.
//!
//! A one-turn heuristic is represented explicitly and is rejected from the
//! value estimate. A statistical radius alone never makes
//! `contract_satisfied` true. The trajectory evaluator below is only a
//! fixed-policy payoff check. It must not be used as a full-game claim.
//!
//! A full-game approximate strategy contract is provided separately. Its
//! constructor requires traceable intervals for the frozen profile payoff and
//! for both players' best responses to that same frozen profile. It computes
//! exploitability from those intervals and never accepts a profile payoff by
//! itself as a game-value or equilibrium certificate.

use std::fmt;

const VALUE_MIN: f64 = 0.0;
const VALUE_MAX: f64 = 1.0;

/// Errors raised while validating an approximate-search contract.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ApproxError {
    InvalidEpsilon,
    InvalidDelta,
    ZeroSamples,
    ZeroThreads,
    ZeroComponents,
    InvalidResidual,
    NonFiniteRadius,
    ObservationOutOfRange { index: usize },
    InvalidIdentity,
    InvalidTrace,
    InvalidCoverage,
}

impl fmt::Display for ApproxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidEpsilon => write!(f, "epsilon must be finite and in (0, 1]"),
            Self::InvalidDelta => write!(f, "delta must be finite and in (0, 1)"),
            Self::ZeroSamples => write!(f, "sample count must be greater than zero"),
            Self::ZeroThreads => write!(f, "thread count must be greater than zero"),
            Self::ZeroComponents => {
                write!(f, "risk-budget component count must be greater than zero")
            }
            Self::InvalidResidual => {
                write!(f, "algorithmic residual must be finite and in [0, 1]")
            }
            Self::NonFiniteRadius => write!(f, "Hoeffding radius is not finite"),
            Self::ObservationOutOfRange { index } => {
                write!(f, "trajectory {index} is outside the [0, 1] value range")
            }
            Self::InvalidIdentity => write!(f, "game and profile identities must be non-zero"),
            Self::InvalidTrace => write!(f, "trace metadata is invalid"),
            Self::InvalidCoverage => write!(f, "best-response coverage metadata is invalid"),
        }
    }
}

impl std::error::Error for ApproxError {}

/// The single global value-error and failure-probability budget.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RiskBudget {
    pub epsilon: f64,
    pub delta: f64,
}

impl RiskBudget {
    pub const fn new(epsilon: f64, delta: f64) -> Self {
        Self { epsilon, delta }
    }

    pub fn validate(self) -> Result<Self, ApproxError> {
        if !self.epsilon.is_finite() || !(VALUE_MIN < self.epsilon && self.epsilon <= VALUE_MAX) {
            return Err(ApproxError::InvalidEpsilon);
        }
        if !self.delta.is_finite() || !(VALUE_MIN < self.delta && self.delta < VALUE_MAX) {
            return Err(ApproxError::InvalidDelta);
        }
        Ok(self)
    }

    /// Allocate the global failure probability across contract components.
    ///
    /// The allocation is deliberately conservative. If every component uses
    /// its allocated probability, a union bound keeps the total failure
    /// probability at most the configured global `delta`.
    pub fn delta_for(self, components: usize) -> Result<f64, ApproxError> {
        let budget = self.validate()?;
        if components == 0 {
            return Err(ApproxError::ZeroComponents);
        }
        Ok(budget.delta / components as f64)
    }
}

/// Configuration shared by approximate-search contract evaluations.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ApproxConfig {
    /// Allowed absolute error in the value range [0, 1].
    pub epsilon: f64,
    /// Global probability that any allocated contract component fails.
    pub delta: f64,
    /// Planned number of bounded real trajectories. The actual trajectory
    /// slice supplied to an evaluation determines its statistical radius.
    pub samples: usize,
    /// Planned worker count. This is metadata in this unconnected contract
    /// module and has no effect on the probability calculation.
    pub threads: usize,
}

impl ApproxConfig {
    pub const fn new(epsilon: f64, delta: f64, samples: usize, threads: usize) -> Self {
        Self {
            epsilon,
            delta,
            samples,
            threads,
        }
    }

    pub fn validate(self) -> Result<Self, ApproxError> {
        RiskBudget::new(self.epsilon, self.delta).validate()?;
        if self.samples == 0 {
            return Err(ApproxError::ZeroSamples);
        }
        if self.threads == 0 {
            return Err(ApproxError::ZeroThreads);
        }
        Ok(self)
    }

    pub fn risk_budget(self) -> Result<RiskBudget, ApproxError> {
        self.validate()?;
        Ok(RiskBudget::new(self.epsilon, self.delta))
    }

    /// Return the per-component failure probability under a union bound.
    pub fn delta_for_components(self, components: usize) -> Result<f64, ApproxError> {
        self.risk_budget()?.delta_for(components)
    }

    /// Compute a Hoeffding radius after allocating the global delta across
    /// `components`.
    pub fn hoeffding_radius_for_components(
        self,
        samples: usize,
        components: usize,
    ) -> Result<f64, ApproxError> {
        let delta = self.delta_for_components(components)?;
        hoeffding_radius(samples, delta)
    }
}

/// A trajectory known by the caller to be a complete real game trajectory.
///
/// Constructing this value is an assertion about the data source. The module
/// does not replay or independently audit the trajectory. Callers must use it
/// only after the complete game trajectory has been generated by the real
/// transition model.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CompleteRealTrajectory {
    value: f64,
}

impl CompleteRealTrajectory {
    pub fn new(value: f64) -> Result<Self, ApproxError> {
        validate_observation(value, 0)?;
        Ok(Self { value })
    }

    pub const fn value(self) -> f64 {
        self.value
    }
}

/// An observation supplied to the contract evaluator.
///
/// `Heuristic` exists so an accidental one-turn rollout cannot be silently
/// treated as a complete game value. Any heuristic observation makes the
/// returned result ineligible for a value estimate and for the global
/// contract.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TrajectoryObservation {
    CompleteReal(CompleteRealTrajectory),
    Heuristic { value: f64 },
}

impl TrajectoryObservation {
    pub fn complete_real(value: f64) -> Result<Self, ApproxError> {
        Ok(Self::CompleteReal(CompleteRealTrajectory::new(value)?))
    }

    pub fn heuristic(value: f64) -> Result<Self, ApproxError> {
        validate_observation(value, 0)?;
        Ok(Self::Heuristic { value })
    }

    fn value(self) -> f64 {
        match self {
            Self::CompleteReal(trajectory) => trajectory.value(),
            Self::Heuristic { value } => value,
        }
    }
}

/// An externally justified bound on the gap between sampled complete-game
/// values and the requested game value.
///
/// The constructor is intentionally named `independent`. It records the
/// caller's independent proof obligation. This module validates only the
/// numeric bound and cannot prove that the bound covers the search residual.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AlgorithmicResidualCertificate {
    bound: f64,
}

impl AlgorithmicResidualCertificate {
    pub fn independent(bound: f64) -> Result<Self, ApproxError> {
        validate_residual(bound)?;
        Ok(Self { bound })
    }

    pub const fn bound(self) -> f64 {
        self.bound
    }
}

/// Residual evidence accepted by the evaluator.
///
/// A heuristic residual is retained as an explicit input so the evaluator can
/// reject it with a visible reason. It can never satisfy the contract.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ResidualEvidence {
    Independent(AlgorithmicResidualCertificate),
    Heuristic { bound: f64 },
}

/// Hoeffding radius for the mean of `samples` independent values in [0, 1].
///
/// The radius is a statistical bound only. It contains no search or game-tree
/// bias, and it does not by itself establish a complete-game value contract.
pub fn hoeffding_radius(samples: usize, delta: f64) -> Result<f64, ApproxError> {
    if samples == 0 {
        return Err(ApproxError::ZeroSamples);
    }
    RiskBudget::new(0.5, delta).validate()?;
    let radius = ((2.0 / delta).ln() / (2.0 * samples as f64)).sqrt();
    if !radius.is_finite() {
        return Err(ApproxError::NonFiniteRadius);
    }
    Ok(radius)
}

/// Build a statistical interval for the mean of independent observations in
/// `[0, 1]`.
///
/// This interval says nothing about search bias, omitted actions, or a game
/// value. Callers that use it for a rollout policy must keep that limitation
/// visible in their result metadata.
pub fn empirical_mean_interval(
    config: ApproxConfig,
    estimate: f64,
    samples: usize,
    components: usize,
) -> Result<(f64, f64, f64), ApproxError> {
    config.validate()?;
    validate_observation(estimate, 0)?;
    let radius = config.hoeffding_radius_for_components(samples, components)?;
    Ok((
        (estimate - radius).max(VALUE_MIN),
        (estimate + radius).min(VALUE_MAX),
        radius,
    ))
}

/// Build a conservative interval when some requested observations are
/// censored. `base_lower` and `base_upper` must include the censored mass as
/// `[0, 1]` before the statistical radius is added. A fully censored batch
/// therefore returns the unconstrained value interval.
pub fn empirical_interval_with_censoring(
    config: ApproxConfig,
    base_lower: f64,
    base_upper: f64,
    completed_samples: usize,
    components: usize,
) -> Result<(f64, f64, f64), ApproxError> {
    config.validate()?;
    if !base_lower.is_finite()
        || !base_upper.is_finite()
        || !(VALUE_MIN..=VALUE_MAX).contains(&base_lower)
        || !(VALUE_MIN..=VALUE_MAX).contains(&base_upper)
        || base_lower > base_upper
    {
        return Err(ApproxError::ObservationOutOfRange { index: 0 });
    }
    if completed_samples == 0 {
        return Ok((VALUE_MIN, VALUE_MAX, VALUE_MAX));
    }
    let radius = config.hoeffding_radius_for_components(completed_samples, components)?;
    Ok((
        (base_lower - radius).max(VALUE_MIN),
        (base_upper + radius).min(VALUE_MAX),
        radius,
    ))
}

/// Why an approximate result cannot claim the requested contract.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ContractFailure {
    MissingCompleteRealTrajectories,
    HeuristicTrajectory { index: usize },
    MissingIndependentResidualCertificate,
    HeuristicResidualEvidence,
    TotalErrorBoundExceedsEpsilon,
}

/// Output of the fixed-policy trajectory evaluator.
///
/// `estimate`, `lower`, and `upper` are populated only from complete real
/// trajectories. They remain an uncertified statistical interval when the
/// independent residual certificate is missing or too large. Even when
/// `contract_satisfied` is true, this type has no best-response evidence and
/// must not be treated as a full-game strategy contract. Use
/// `audit_full_game_contract` for that claim.
#[derive(Clone, Debug, PartialEq)]
pub struct ApproximateResult {
    /// Empirical mean of complete real trajectories. It is absent when a
    /// heuristic observation was supplied.
    pub estimate: Option<f64>,
    /// Lower endpoint after statistical and, when present, residual bounds.
    pub lower: Option<f64>,
    /// Upper endpoint after statistical and, when present, residual bounds.
    pub upper: Option<f64>,
    /// Hoeffding radius allocated from the global delta budget.
    pub confidence_radius: Option<f64>,
    /// Independent residual bound, when one was supplied.
    pub algorithmic_residual: Option<f64>,
    /// Number of components sharing the global delta budget.
    pub components: usize,
    /// Delta assigned to this component by the union bound.
    pub allocated_delta: Option<f64>,
    pub epsilon: f64,
    pub delta: f64,
    /// Number of complete real trajectories used in the estimate.
    pub trajectory_count: usize,
    pub contract_satisfied: bool,
    pub failure_reasons: Vec<ContractFailure>,
}

impl ApproximateResult {
    /// Evaluate observations against the global epsilon-delta contract.
    ///
    /// A result is contract-satisfied only if all observations are complete
    /// real trajectories and `residual` contains an independent certificate.
    /// Heuristic observations are never included in the returned estimate.
    pub fn evaluate(
        config: ApproxConfig,
        observations: &[TrajectoryObservation],
        residual: Option<ResidualEvidence>,
        components: usize,
    ) -> Result<Self, ApproxError> {
        config.validate()?;
        let allocated_delta = config.delta_for_components(components)?;

        if let Some(evidence) = residual {
            let bound = match evidence {
                ResidualEvidence::Independent(certificate) => certificate.bound(),
                ResidualEvidence::Heuristic { bound } => {
                    validate_residual(bound)?;
                    bound
                }
            };
            validate_residual(bound)?;
        }

        for (index, observation) in observations.iter().copied().enumerate() {
            validate_observation(observation.value(), index)?;
        }

        let mut failure_reasons = Vec::new();
        let mut complete_values = Vec::with_capacity(observations.len());
        for (index, observation) in observations.iter().copied().enumerate() {
            match observation {
                TrajectoryObservation::CompleteReal(trajectory) => {
                    complete_values.push(trajectory.value());
                }
                TrajectoryObservation::Heuristic { .. } => {
                    failure_reasons.push(ContractFailure::HeuristicTrajectory { index });
                }
            }
        }

        if complete_values.is_empty() {
            failure_reasons.push(ContractFailure::MissingCompleteRealTrajectories);
        }

        let independent_residual = match residual {
            Some(ResidualEvidence::Independent(certificate)) => Some(certificate.bound()),
            Some(ResidualEvidence::Heuristic { .. }) => {
                failure_reasons.push(ContractFailure::HeuristicResidualEvidence);
                None
            }
            None => {
                failure_reasons.push(ContractFailure::MissingIndependentResidualCertificate);
                None
            }
        };

        let has_heuristic_observation = failure_reasons
            .iter()
            .any(|reason| matches!(reason, ContractFailure::HeuristicTrajectory { .. }));

        let (estimate, lower, upper, confidence_radius, total_error_bound) =
            if complete_values.is_empty() || has_heuristic_observation {
                (None, None, None, None, None)
            } else {
                let estimate = complete_values.iter().sum::<f64>() / complete_values.len() as f64;
                let confidence_radius = hoeffding_radius(complete_values.len(), allocated_delta)?;
                let total_error_bound = confidence_radius + independent_residual.unwrap_or(0.0);
                (
                    Some(estimate),
                    Some((estimate - total_error_bound).max(VALUE_MIN)),
                    Some((estimate + total_error_bound).min(VALUE_MAX)),
                    Some(confidence_radius),
                    Some(total_error_bound),
                )
            };

        if total_error_bound.is_some_and(|bound| bound > config.epsilon) {
            failure_reasons.push(ContractFailure::TotalErrorBoundExceedsEpsilon);
        }

        Ok(Self {
            estimate,
            lower,
            upper,
            confidence_radius,
            algorithmic_residual: independent_residual,
            components,
            allocated_delta: Some(allocated_delta),
            epsilon: config.epsilon,
            delta: config.delta,
            trajectory_count: complete_values.len(),
            contract_satisfied: failure_reasons.is_empty(),
            failure_reasons,
        })
    }

    /// Convenience entry point for callers that already hold complete real
    /// trajectories. It cannot accept heuristic observations by construction.
    pub fn from_complete_real_trajectories(
        config: ApproxConfig,
        trajectories: &[CompleteRealTrajectory],
        certificate: Option<AlgorithmicResidualCertificate>,
        components: usize,
    ) -> Result<Self, ApproxError> {
        let observations: Vec<_> = trajectories
            .iter()
            .copied()
            .map(TrajectoryObservation::CompleteReal)
            .collect();
        Self::evaluate(
            config,
            &observations,
            certificate.map(ResidualEvidence::Independent),
            components,
        )
    }
}

/// Identity of one game and one frozen pair of strategies.
///
/// The contract layer uses this value to prevent a profile payoff from being
/// paired with best-response searches from another profile or another game.
/// The caller should derive both fields from a canonical, reproducible
/// serialization of the game and the two frozen policies.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FrozenProfile {
    game_id: u64,
    profile_id: u64,
}

impl FrozenProfile {
    pub fn new(game_id: u64, profile_id: u64) -> Result<Self, ApproxError> {
        if game_id == 0 || profile_id == 0 {
            return Err(ApproxError::InvalidIdentity);
        }
        Ok(Self {
            game_id,
            profile_id,
        })
    }

    pub const fn game_id(self) -> u64 {
        self.game_id
    }

    pub const fn profile_id(self) -> u64 {
        self.profile_id
    }
}

/// A trace receipt for one statistically or deterministically bounded stream.
///
/// `stream_id` identifies the independent random or proof stream. The full
/// game contract rejects reuse of a stream between the profile payoff and the
/// two best-response bounds. `allocated_delta` is the failure budget already
/// included in this interval. It is summed across the three receipts and
/// checked against the global configuration.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TraceReceipt {
    trace_id: u64,
    stream_id: u64,
    sample_count: usize,
    allocated_delta: f64,
}

impl TraceReceipt {
    pub fn new(
        trace_id: u64,
        stream_id: u64,
        sample_count: usize,
        allocated_delta: f64,
    ) -> Result<Self, ApproxError> {
        if trace_id == 0
            || stream_id == 0
            || sample_count == 0
            || !allocated_delta.is_finite()
            || allocated_delta < 0.0
            || allocated_delta >= 1.0
        {
            return Err(ApproxError::InvalidTrace);
        }
        Ok(Self {
            trace_id,
            stream_id,
            sample_count,
            allocated_delta,
        })
    }

    pub const fn trace_id(self) -> u64 {
        self.trace_id
    }

    pub const fn stream_id(self) -> u64 {
        self.stream_id
    }

    pub const fn sample_count(self) -> usize {
        self.sample_count
    }

    pub const fn allocated_delta(self) -> f64 {
        self.allocated_delta
    }
}

/// A closed interval in the normalized P1 payoff range `[0, 1]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ValueInterval {
    lower: f64,
    upper: f64,
}

impl ValueInterval {
    pub fn new(lower: f64, upper: f64) -> Result<Self, ApproxError> {
        if !lower.is_finite()
            || !upper.is_finite()
            || !(VALUE_MIN..=VALUE_MAX).contains(&lower)
            || !(VALUE_MIN..=VALUE_MAX).contains(&upper)
            || lower > upper
        {
            return Err(ApproxError::ObservationOutOfRange { index: 0 });
        }
        Ok(Self { lower, upper })
    }

    pub const fn lower(self) -> f64 {
        self.lower
    }

    pub const fn upper(self) -> f64 {
        self.upper
    }

    pub fn width(self) -> f64 {
        self.upper - self.lower
    }
}

/// One outcome of a deterministic response action.
///
/// The outcome is already conditioned on the frozen opponent policy. A
/// caller can therefore build one action by mixing the opponent's legal
/// replies with the real transition probabilities, then pass the resulting
/// chance outcomes to [`ResponseAction`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ResponseOutcome {
    /// Continue at another response-search node.
    Node(usize),
    /// Finish with an independently established P1 payoff interval.
    Terminal(ValueInterval),
}

/// A chance branch of a response action.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResponseEdge {
    probability: f64,
    outcome: ResponseOutcome,
}

impl ResponseEdge {
    pub const fn node(probability: f64, node: usize) -> Self {
        Self {
            probability,
            outcome: ResponseOutcome::Node(node),
        }
    }

    pub const fn terminal(probability: f64, value: ValueInterval) -> Self {
        Self {
            probability,
            outcome: ResponseOutcome::Terminal(value),
        }
    }

    pub const fn probability(self) -> f64 {
        self.probability
    }

    pub const fn outcome(self) -> ResponseOutcome {
        self.outcome
    }
}

/// All chance outcomes currently expanded for one response action.
///
/// Probabilities that do not sum to one are retained as an unknown residual.
/// The residual contributes `[0, residual]` in the normalized payoff range.
/// This makes an incomplete transition expansion safe while keeping it
/// visibly uncertified through [`ResponseIntervalResult`].
#[derive(Clone, Debug, PartialEq)]
pub struct ResponseAction {
    edges: Vec<ResponseEdge>,
}

impl ResponseAction {
    pub fn new(edges: Vec<ResponseEdge>) -> Result<Self, ResponseIntervalError> {
        let mut probability = 0.0;
        for edge in &edges {
            if !edge.probability.is_finite() || edge.probability < 0.0 {
                return Err(ResponseIntervalError::InvalidProbability);
            }
            probability += edge.probability;
        }
        if !probability.is_finite() || probability > 1.0 {
            return Err(ResponseIntervalError::InvalidProbability);
        }
        Ok(Self { edges })
    }

    pub fn complete(edges: Vec<ResponseEdge>) -> Result<Self, ResponseIntervalError> {
        let action = Self::new(edges)?;
        if action.unexplored_probability() > 1e-12 {
            return Err(ResponseIntervalError::IncompleteChanceAction);
        }
        Ok(action)
    }

    pub fn edges(&self) -> &[ResponseEdge] {
        &self.edges
    }

    pub fn explored_probability(&self) -> f64 {
        self.edges.iter().map(|edge| edge.probability).sum()
    }

    pub fn unexplored_probability(&self) -> f64 {
        (1.0 - self.explored_probability()).max(0.0)
    }

    pub fn is_complete(&self) -> bool {
        self.unexplored_probability() <= 1e-12
    }
}

/// One node of a fixed-opponent best-response graph.
///
/// `legal_actions` is the full response action count at this state. The
/// supplied `actions` are the actions actually expanded. Any omitted action
/// is conservatively assigned `[0, 1]`, so omitting actions can widen a result
/// but cannot manufacture a best-response bound.
#[derive(Clone, Debug, PartialEq)]
pub struct ResponseNode {
    terminal: Option<ValueInterval>,
    legal_actions: usize,
    actions: Vec<ResponseAction>,
}

impl ResponseNode {
    pub const fn terminal(value: ValueInterval) -> Self {
        Self {
            terminal: Some(value),
            legal_actions: 0,
            actions: Vec::new(),
        }
    }

    pub fn with_actions(
        legal_actions: usize,
        actions: Vec<ResponseAction>,
    ) -> Result<Self, ResponseIntervalError> {
        if legal_actions == 0 || actions.len() > legal_actions {
            return Err(ResponseIntervalError::InvalidActionCoverage);
        }
        Ok(Self {
            terminal: None,
            legal_actions,
            actions,
        })
    }

    pub const fn is_terminal(&self) -> bool {
        self.terminal.is_some()
    }

    pub const fn legal_actions(&self) -> usize {
        self.legal_actions
    }

    pub fn evaluated_actions(&self) -> usize {
        self.actions.len()
    }

    pub fn actions(&self) -> &[ResponseAction] {
        &self.actions
    }

    pub fn is_complete(&self) -> bool {
        self.terminal.is_some()
            || (self.actions.len() == self.legal_actions
                && self.actions.iter().all(ResponseAction::is_complete))
    }
}

/// Errors found while constructing or evaluating a response interval graph.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResponseIntervalError {
    InvalidProbability,
    IncompleteChanceAction,
    InvalidActionCoverage,
    InvalidValueInterval,
    InvalidNode { node: usize },
    CyclicGraph,
    MissingChildValue { node: usize },
}

/// The deterministic result and an audit summary for a response search.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResponseIntervalResult {
    interval: ValueInterval,
    reachable_nodes: usize,
    incomplete_nodes: usize,
    incomplete_chance_actions: usize,
    uncertain_terminal_values: usize,
}

impl ResponseIntervalResult {
    pub const fn interval(self) -> ValueInterval {
        self.interval
    }

    pub const fn reachable_nodes(self) -> usize {
        self.reachable_nodes
    }

    pub const fn incomplete_nodes(self) -> usize {
        self.incomplete_nodes
    }

    pub const fn incomplete_chance_actions(self) -> usize {
        self.incomplete_chance_actions
    }

    pub const fn uncertain_terminal_values(self) -> usize {
        self.uncertain_terminal_values
    }

    pub const fn is_deterministic_complete(self) -> bool {
        self.incomplete_nodes == 0
            && self.incomplete_chance_actions == 0
            && self.uncertain_terminal_values == 0
    }
}

/// Solve a finite response graph against a frozen opponent policy.
///
/// P1 takes the maximum over every legal response action. P2 takes the
/// minimum in P1 payoff orientation. The graph is required to be acyclic,
/// matching the finite-PP response subgames used by the solver. A caller can
/// use incomplete nodes during progressive widening, but the result remains
/// explicitly marked incomplete until every legal action and chance branch is
/// present.
#[derive(Clone, Debug, PartialEq)]
pub struct ResponseIntervalGraph {
    root: usize,
    nodes: Vec<ResponseNode>,
}

impl ResponseIntervalGraph {
    pub fn new(root: usize, nodes: Vec<ResponseNode>) -> Result<Self, ResponseIntervalError> {
        if root >= nodes.len() {
            return Err(ResponseIntervalError::InvalidNode { node: root });
        }
        for node in &nodes {
            for action in &node.actions {
                for edge in &action.edges {
                    if let ResponseOutcome::Node(child) = edge.outcome {
                        if child >= nodes.len() {
                            return Err(ResponseIntervalError::InvalidNode { node: child });
                        }
                    }
                }
            }
        }
        Ok(Self { root, nodes })
    }

    pub const fn root(&self) -> usize {
        self.root
    }

    pub fn nodes(&self) -> &[ResponseNode] {
        &self.nodes
    }

    pub fn solve(&self, player: Player) -> Result<ResponseIntervalResult, ResponseIntervalError> {
        use std::collections::VecDeque;

        let mut reachable = vec![false; self.nodes.len()];
        let mut pending = vec![self.root];
        while let Some(node) = pending.pop() {
            if reachable[node] {
                continue;
            }
            reachable[node] = true;
            for action in &self.nodes[node].actions {
                for edge in &action.edges {
                    if let ResponseOutcome::Node(child) = edge.outcome {
                        pending.push(child);
                    }
                }
            }
        }

        let mut remaining_children = vec![0usize; self.nodes.len()];
        let mut dependents = vec![Vec::<usize>::new(); self.nodes.len()];
        for (node_id, node) in self.nodes.iter().enumerate() {
            if !reachable[node_id] {
                continue;
            }
            for action in &node.actions {
                for edge in &action.edges {
                    if let ResponseOutcome::Node(child) = edge.outcome {
                        remaining_children[node_id] += 1;
                        dependents[child].push(node_id);
                    }
                }
            }
        }

        let mut ready = VecDeque::new();
        for (node_id, &count) in remaining_children.iter().enumerate() {
            if reachable[node_id] && count == 0 {
                ready.push_back(node_id);
            }
        }

        let mut values = vec![None; self.nodes.len()];
        let mut processed = 0usize;
        while let Some(node_id) = ready.pop_front() {
            values[node_id] = Some(self.evaluate_node(node_id, player, &values)?);
            processed += 1;
            for &parent in &dependents[node_id] {
                remaining_children[parent] -= 1;
                if remaining_children[parent] == 0 {
                    ready.push_back(parent);
                }
            }
        }
        let reachable_nodes = reachable.iter().filter(|&&seen| seen).count();
        if processed != reachable_nodes {
            return Err(ResponseIntervalError::CyclicGraph);
        }
        let interval = values[self.root]
            .ok_or(ResponseIntervalError::MissingChildValue { node: self.root })?;

        let mut incomplete_nodes = 0;
        let mut incomplete_chance_actions = 0;
        let mut uncertain_terminal_values = 0;
        for (node_id, node) in self.nodes.iter().enumerate() {
            if !reachable[node_id] {
                continue;
            }
            if !node.is_complete() {
                incomplete_nodes += 1;
            }
            if let Some(value) = node.terminal {
                if value.width() > 0.0 {
                    uncertain_terminal_values += 1;
                }
            }
            incomplete_chance_actions += node
                .actions
                .iter()
                .filter(|action| !action.is_complete())
                .count();
        }

        Ok(ResponseIntervalResult {
            interval,
            reachable_nodes,
            incomplete_nodes,
            incomplete_chance_actions,
            uncertain_terminal_values,
        })
    }

    fn evaluate_node(
        &self,
        node_id: usize,
        player: Player,
        values: &[Option<ValueInterval>],
    ) -> Result<ValueInterval, ResponseIntervalError> {
        let node = &self.nodes[node_id];
        if let Some(value) = node.terminal {
            return Ok(value);
        }

        let mut action_intervals = Vec::with_capacity(node.actions.len());
        for action in &node.actions {
            let mut lower = 0.0;
            let mut upper = 0.0;
            let mut probability = 0.0;
            for edge in &action.edges {
                let value = match edge.outcome {
                    ResponseOutcome::Node(child) => values[child]
                        .ok_or(ResponseIntervalError::MissingChildValue { node: child })?,
                    ResponseOutcome::Terminal(value) => value,
                };
                probability += edge.probability;
                lower += edge.probability * value.lower();
                upper += edge.probability * value.upper();
            }
            let residual = (1.0 - probability).max(0.0);
            action_intervals.push(response_interval(
                lower.next_down().max(VALUE_MIN),
                (upper + residual).next_up().min(VALUE_MAX),
            )?);
        }

        if node.actions.len() < node.legal_actions {
            return Ok(match player {
                Player::P1 => response_interval(
                    action_intervals
                        .iter()
                        .map(|value| value.lower())
                        .fold(VALUE_MIN, f64::max),
                    VALUE_MAX,
                )?,
                Player::P2 => response_interval(
                    VALUE_MIN,
                    action_intervals
                        .iter()
                        .map(|value| value.upper())
                        .fold(VALUE_MAX, f64::min),
                )?,
            });
        }

        if action_intervals.is_empty() {
            return Err(ResponseIntervalError::InvalidActionCoverage);
        }
        match player {
            Player::P1 => response_interval(
                action_intervals
                    .iter()
                    .map(|value| value.lower())
                    .fold(VALUE_MIN, f64::max),
                action_intervals
                    .iter()
                    .map(|value| value.upper())
                    .fold(VALUE_MIN, f64::max),
            ),
            Player::P2 => response_interval(
                action_intervals
                    .iter()
                    .map(|value| value.lower())
                    .fold(VALUE_MAX, f64::min),
                action_intervals
                    .iter()
                    .map(|value| value.upper())
                    .fold(VALUE_MAX, f64::min),
            ),
        }
    }
}

/// Auditable evidence for one deterministic response search.
///
/// The graph result is the safe interval for the graph that was actually
/// supplied. `unexpanded_continuation_nodes` records response branches that
/// still lack a full continuation search. Such evidence remains useful for
/// scheduling, but it cannot be promoted to a full-game best-response bound.
#[derive(Clone, Debug, PartialEq)]
pub struct ResponseIntervalEvidence {
    result: ResponseIntervalResult,
    legal_root_actions: usize,
    evaluated_root_actions: usize,
    unexpanded_continuation_nodes: Vec<usize>,
}

impl ResponseIntervalEvidence {
    pub fn from_graph(
        graph: &ResponseIntervalGraph,
        player: Player,
        legal_root_actions: usize,
        evaluated_root_actions: usize,
        mut unexpanded_continuation_nodes: Vec<usize>,
    ) -> Result<Self, ResponseIntervalError> {
        if legal_root_actions == 0 || evaluated_root_actions > legal_root_actions {
            return Err(ResponseIntervalError::InvalidActionCoverage);
        }
        let root = &graph.nodes()[graph.root()];
        if root.is_terminal()
            || root.legal_actions() != legal_root_actions
            || root.evaluated_actions() != evaluated_root_actions
        {
            return Err(ResponseIntervalError::InvalidActionCoverage);
        }
        unexpanded_continuation_nodes.sort_unstable();
        unexpanded_continuation_nodes.dedup();
        Ok(Self {
            result: graph.solve(player)?,
            legal_root_actions,
            evaluated_root_actions,
            unexpanded_continuation_nodes,
        })
    }

    pub const fn interval(&self) -> ValueInterval {
        self.result.interval()
    }

    pub const fn legal_root_actions(&self) -> usize {
        self.legal_root_actions
    }

    pub const fn evaluated_root_actions(&self) -> usize {
        self.evaluated_root_actions
    }

    pub const fn omitted_root_actions(&self) -> usize {
        self.legal_root_actions - self.evaluated_root_actions
    }

    pub fn unexpanded_continuation_nodes(&self) -> &[usize] {
        &self.unexpanded_continuation_nodes
    }

    pub const fn incomplete_graph_nodes(&self) -> usize {
        self.result.incomplete_nodes()
    }

    pub const fn incomplete_chance_actions(&self) -> usize {
        self.result.incomplete_chance_actions()
    }

    pub const fn is_full_game_complete(&self) -> bool {
        self.evaluated_root_actions == self.legal_root_actions
            && self.unexpanded_continuation_nodes.is_empty()
            && self.result.is_deterministic_complete()
    }
}

fn response_interval(lower: f64, upper: f64) -> Result<ValueInterval, ResponseIntervalError> {
    ValueInterval::new(lower, upper).map_err(|_| ResponseIntervalError::InvalidValueInterval)
}

/// Evidence for a payoff interval under both frozen policies.
///
/// The type deliberately has no heuristic constructor. A caller may still
/// provide an invalid receipt by lying about its producer, so the caller must
/// retain the trace identified by the receipt for an external audit. This
/// module checks that the receipt is present, non-empty, and budgeted.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProfilePayoffEvidence {
    receipt: TraceReceipt,
}

impl ProfilePayoffEvidence {
    pub const fn new(receipt: TraceReceipt) -> Self {
        Self { receipt }
    }

    pub const fn receipt(self) -> TraceReceipt {
        self.receipt
    }
}

/// Coverage metadata for a best-response interval.
///
/// `unexplored_bound` is the safe payoff envelope for responses omitted from
/// explicit search. For a complete response enumeration, use
/// `evaluated_actions == legal_actions` and `[0, 0]`. If actions are omitted,
/// the envelope must be carried into the resulting best-response interval.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BestResponseEvidence {
    receipt: TraceReceipt,
    legal_actions: usize,
    evaluated_actions: usize,
    unexplored_bound: ValueInterval,
}

impl BestResponseEvidence {
    pub fn new(
        receipt: TraceReceipt,
        legal_actions: usize,
        evaluated_actions: usize,
        unexplored_bound: ValueInterval,
    ) -> Result<Self, ApproxError> {
        if legal_actions == 0
            || evaluated_actions == 0
            || evaluated_actions > legal_actions
            || (evaluated_actions == legal_actions
                && (unexplored_bound.lower() != VALUE_MIN || unexplored_bound.upper() != VALUE_MIN))
        {
            return Err(ApproxError::InvalidCoverage);
        }
        Ok(Self {
            receipt,
            legal_actions,
            evaluated_actions,
            unexplored_bound,
        })
    }

    pub const fn receipt(self) -> TraceReceipt {
        self.receipt
    }

    pub const fn legal_actions(self) -> usize {
        self.legal_actions
    }

    pub const fn evaluated_actions(self) -> usize {
        self.evaluated_actions
    }

    pub const fn unexplored_actions(self) -> usize {
        self.legal_actions - self.evaluated_actions
    }

    pub const fn unexplored_bound(self) -> ValueInterval {
        self.unexplored_bound
    }
}

/// A traceable interval for the payoff of a fixed strategy profile.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProfilePayoffInterval {
    profile: FrozenProfile,
    interval: ValueInterval,
    evidence: ProfilePayoffEvidence,
}

impl ProfilePayoffInterval {
    pub const fn new(
        profile: FrozenProfile,
        interval: ValueInterval,
        evidence: ProfilePayoffEvidence,
    ) -> Self {
        Self {
            profile,
            interval,
            evidence,
        }
    }

    pub const fn profile(self) -> FrozenProfile {
        self.profile
    }

    pub const fn interval(self) -> ValueInterval {
        self.interval
    }

    pub const fn evidence(self) -> ProfilePayoffEvidence {
        self.evidence
    }
}

/// Which player is being optimized in a best-response search.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Player {
    P1,
    P2,
}

/// A traceable interval for a full best response against one frozen policy.
///
/// All values use P1's payoff orientation. Therefore P1's best response is a
/// maximum and P2's best response is a minimum. The direction is used when
/// deriving exploitability and when checking omitted-response envelopes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BestResponseInterval {
    profile: FrozenProfile,
    player: Player,
    interval: ValueInterval,
    evidence: BestResponseEvidence,
}

impl BestResponseInterval {
    pub const fn new(
        profile: FrozenProfile,
        player: Player,
        interval: ValueInterval,
        evidence: BestResponseEvidence,
    ) -> Self {
        Self {
            profile,
            player,
            interval,
            evidence,
        }
    }

    pub const fn profile(self) -> FrozenProfile {
        self.profile
    }

    pub const fn player(self) -> Player {
        self.player
    }

    pub const fn interval(self) -> ValueInterval {
        self.interval
    }

    pub const fn evidence(self) -> BestResponseEvidence {
        self.evidence
    }
}

/// Reasons why a set of strategy intervals cannot be called a full-game
/// approximate contract.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FullGameContractFailure {
    InvalidConfiguration,
    MissingProfilePayoff,
    MissingP1BestResponse,
    MissingP2BestResponse,
    ProfileMismatch,
    GameMismatch,
    WrongP1BestResponseRole,
    WrongP2BestResponseRole,
    DuplicateTrace,
    SharedSampleStream,
    TraceDeltaExceedsGlobalBudget,
    P1BestResponseBelowProfile,
    P2BestResponseAboveProfile,
    BestResponseOrderingInconsistent,
    P1UnexploredResponsesNotCovered,
    P2UnexploredResponsesNotCovered,
    P1ExploitabilityExceedsEpsilon,
    P2ExploitabilityExceedsEpsilon,
}

impl fmt::Display for FullGameContractFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::InvalidConfiguration => "approximate contract configuration is invalid",
            Self::MissingProfilePayoff => "profile payoff interval is missing",
            Self::MissingP1BestResponse => "P1 best-response interval is missing",
            Self::MissingP2BestResponse => "P2 best-response interval is missing",
            Self::ProfileMismatch => "evidence refers to different frozen profiles",
            Self::GameMismatch => "evidence refers to different games",
            Self::WrongP1BestResponseRole => "the P1 best-response evidence has the wrong role",
            Self::WrongP2BestResponseRole => "the P2 best-response evidence has the wrong role",
            Self::DuplicateTrace => "two contract components reuse a trace id",
            Self::SharedSampleStream => "two contract components reuse a sample stream",
            Self::TraceDeltaExceedsGlobalBudget => {
                "component failure budgets exceed the global delta"
            }
            Self::P1BestResponseBelowProfile => {
                "the P1 best-response interval is below the profile payoff"
            }
            Self::P2BestResponseAboveProfile => {
                "the P2 best-response interval is above the profile payoff"
            }
            Self::BestResponseOrderingInconsistent => {
                "the P2 best-response interval is above the P1 best-response interval"
            }
            Self::P1UnexploredResponsesNotCovered => {
                "the P1 best-response interval does not cover omitted responses"
            }
            Self::P2UnexploredResponsesNotCovered => {
                "the P2 best-response interval does not cover omitted responses"
            }
            Self::P1ExploitabilityExceedsEpsilon => "P1 exploitability exceeds epsilon",
            Self::P2ExploitabilityExceedsEpsilon => "P2 exploitability exceeds epsilon",
        };
        f.write_str(message)
    }
}

/// Diagnostics produced before a full-game contract can be constructed.
///
/// The optional inputs make missing evidence explicit. A caller must call
/// `into_contract` and handle the error before it may obtain the opaque
/// `FullGameApproximateContract` type.
#[derive(Clone, Debug, PartialEq)]
pub struct FullGameContractAudit {
    config: ApproxConfig,
    profile_payoff: Option<ProfilePayoffInterval>,
    p1_best_response: Option<BestResponseInterval>,
    p2_best_response: Option<BestResponseInterval>,
    p1_exploitability: Option<ValueInterval>,
    p2_exploitability: Option<ValueInterval>,
    game_value: Option<ValueInterval>,
    nash_conv_lower: Option<f64>,
    nash_conv_upper: Option<f64>,
    failure_reasons: Vec<FullGameContractFailure>,
}

impl FullGameContractAudit {
    pub fn contract_satisfied(&self) -> bool {
        self.failure_reasons.is_empty()
            && self.profile_payoff.is_some()
            && self.p1_best_response.is_some()
            && self.p2_best_response.is_some()
            && self.p1_exploitability.is_some()
            && self.p2_exploitability.is_some()
            && self.game_value.is_some()
            && self.nash_conv_lower.is_some()
            && self.nash_conv_upper.is_some()
    }

    pub fn failure_reasons(&self) -> &[FullGameContractFailure] {
        &self.failure_reasons
    }

    pub const fn config(&self) -> ApproxConfig {
        self.config
    }

    pub const fn profile_payoff(&self) -> Option<ProfilePayoffInterval> {
        self.profile_payoff
    }

    pub const fn p1_best_response(&self) -> Option<BestResponseInterval> {
        self.p1_best_response
    }

    pub const fn p2_best_response(&self) -> Option<BestResponseInterval> {
        self.p2_best_response
    }

    pub const fn p1_exploitability(&self) -> Option<ValueInterval> {
        self.p1_exploitability
    }

    pub const fn p2_exploitability(&self) -> Option<ValueInterval> {
        self.p2_exploitability
    }

    pub const fn game_value(&self) -> Option<ValueInterval> {
        self.game_value
    }

    pub const fn nash_conv_interval(&self) -> Option<(f64, f64)> {
        match (self.nash_conv_lower, self.nash_conv_upper) {
            (Some(lower), Some(upper)) => Some((lower, upper)),
            _ => None,
        }
    }

    pub fn into_contract(self) -> Result<FullGameApproximateContract, Self> {
        if !self.contract_satisfied() {
            return Err(self);
        }
        let Some(profile_payoff) = self.profile_payoff else {
            return Err(self);
        };
        let Some(p1_best_response) = self.p1_best_response else {
            return Err(self);
        };
        let Some(p2_best_response) = self.p2_best_response else {
            return Err(self);
        };
        let Some(p1_exploitability) = self.p1_exploitability else {
            return Err(self);
        };
        let Some(p2_exploitability) = self.p2_exploitability else {
            return Err(self);
        };
        let Some(game_value) = self.game_value else {
            return Err(self);
        };
        let Some(nash_conv_lower) = self.nash_conv_lower else {
            return Err(self);
        };
        let Some(nash_conv_upper) = self.nash_conv_upper else {
            return Err(self);
        };

        Ok(FullGameApproximateContract {
            config: self.config,
            profile: profile_payoff.profile(),
            profile_payoff,
            p1_best_response,
            p2_best_response,
            p1_exploitability,
            p2_exploitability,
            game_value,
            nash_conv_lower,
            nash_conv_upper,
        })
    }
}

/// A value that has passed the full-game approximate strategy contract.
///
/// This type is intentionally opaque. It can only be obtained from
/// `FullGameContractAudit::into_contract`, after all three traceable intervals
/// are present, refer to one frozen profile, fit the shared delta budget, and
/// have both exploitability upper bounds at most epsilon.
#[derive(Clone, Debug, PartialEq)]
pub struct FullGameApproximateContract {
    config: ApproxConfig,
    profile: FrozenProfile,
    profile_payoff: ProfilePayoffInterval,
    p1_best_response: BestResponseInterval,
    p2_best_response: BestResponseInterval,
    p1_exploitability: ValueInterval,
    p2_exploitability: ValueInterval,
    game_value: ValueInterval,
    nash_conv_lower: f64,
    nash_conv_upper: f64,
}

impl FullGameApproximateContract {
    pub const fn config(&self) -> ApproxConfig {
        self.config
    }

    pub const fn profile(&self) -> FrozenProfile {
        self.profile
    }

    pub const fn profile_payoff(&self) -> ProfilePayoffInterval {
        self.profile_payoff
    }

    pub const fn p1_best_response(&self) -> BestResponseInterval {
        self.p1_best_response
    }

    pub const fn p2_best_response(&self) -> BestResponseInterval {
        self.p2_best_response
    }

    pub const fn p1_exploitability(&self) -> ValueInterval {
        self.p1_exploitability
    }

    pub const fn p2_exploitability(&self) -> ValueInterval {
        self.p2_exploitability
    }

    /// A safe interval for the full game's minimax value.
    ///
    /// For fixed P1 policy, the P2 best-response payoff is a lower bound on
    /// the minimax value. For fixed P2 policy, the P1 best-response payoff is
    /// an upper bound. Both sides are retained as intervals here.
    pub const fn game_value(&self) -> ValueInterval {
        self.game_value
    }

    pub const fn nash_conv_interval(&self) -> (f64, f64) {
        (self.nash_conv_lower, self.nash_conv_upper)
    }

    pub const fn component_receipts(&self) -> [TraceReceipt; 3] {
        [
            self.profile_payoff.evidence().receipt(),
            self.p1_best_response.evidence().receipt(),
            self.p2_best_response.evidence().receipt(),
        ]
    }

    pub const fn max_exploitability_upper(&self) -> f64 {
        if self.p1_exploitability.upper() > self.p2_exploitability.upper() {
            self.p1_exploitability.upper()
        } else {
            self.p2_exploitability.upper()
        }
    }
}

/// Audit the evidence needed for a full-game approximate strategy contract.
///
/// All payoff intervals are from P1's perspective. Let `p` be the frozen
/// profile payoff, `b1` P1's best response payoff, and `b2` P2's best response
/// payoff. The derived intervals are
///
/// ```text
/// P1 regret = max(0, b1 - p)
/// P2 regret = max(0, p - b2)
/// game value = [b2.lower, b1.upper]
/// ```
///
/// The profile is accepted as an epsilon-approximate full-game strategy only
/// when both regret upper bounds are at most epsilon. A profile payoff mean or
/// a candidate response alone can therefore never produce the opaque contract
/// type.
pub fn audit_full_game_contract(
    config: ApproxConfig,
    profile_payoff: Option<ProfilePayoffInterval>,
    p1_best_response: Option<BestResponseInterval>,
    p2_best_response: Option<BestResponseInterval>,
) -> FullGameContractAudit {
    let mut failure_reasons = Vec::new();
    if config.validate().is_err() {
        failure_reasons.push(FullGameContractFailure::InvalidConfiguration);
    }
    if profile_payoff.is_none() {
        failure_reasons.push(FullGameContractFailure::MissingProfilePayoff);
    }
    if p1_best_response.is_none() {
        failure_reasons.push(FullGameContractFailure::MissingP1BestResponse);
    }
    if p2_best_response.is_none() {
        failure_reasons.push(FullGameContractFailure::MissingP2BestResponse);
    }

    if let (Some(profile), Some(p1), Some(p2)) =
        (profile_payoff, p1_best_response, p2_best_response)
    {
        let profile_id = profile.profile();
        if p1.profile().game_id() != profile_id.game_id()
            || p2.profile().game_id() != profile_id.game_id()
        {
            failure_reasons.push(FullGameContractFailure::GameMismatch);
        }
        if p1.profile().profile_id() != profile_id.profile_id()
            || p2.profile().profile_id() != profile_id.profile_id()
        {
            failure_reasons.push(FullGameContractFailure::ProfileMismatch);
        }
        if p1.player() != Player::P1 {
            failure_reasons.push(FullGameContractFailure::WrongP1BestResponseRole);
        }
        if p2.player() != Player::P2 {
            failure_reasons.push(FullGameContractFailure::WrongP2BestResponseRole);
        }

        let profile_receipt = profile.evidence().receipt();
        let p1_receipt = p1.evidence().receipt();
        let p2_receipt = p2.evidence().receipt();
        let trace_ids = [
            profile_receipt.trace_id(),
            p1_receipt.trace_id(),
            p2_receipt.trace_id(),
        ];
        if trace_ids[0] == trace_ids[1]
            || trace_ids[0] == trace_ids[2]
            || trace_ids[1] == trace_ids[2]
        {
            failure_reasons.push(FullGameContractFailure::DuplicateTrace);
        }
        let stream_ids = [
            profile_receipt.stream_id(),
            p1_receipt.stream_id(),
            p2_receipt.stream_id(),
        ];
        if stream_ids[0] == stream_ids[1]
            || stream_ids[0] == stream_ids[2]
            || stream_ids[1] == stream_ids[2]
        {
            failure_reasons.push(FullGameContractFailure::SharedSampleStream);
        }
        let delta_sum = profile_receipt.allocated_delta()
            + p1_receipt.allocated_delta()
            + p2_receipt.allocated_delta();
        if config.validate().is_ok() && delta_sum > config.delta {
            failure_reasons.push(FullGameContractFailure::TraceDeltaExceedsGlobalBudget);
        }

        let profile_interval = profile.interval();
        let p1_interval = p1.interval();
        let p2_interval = p2.interval();
        if p1_interval.upper() < profile_interval.lower() {
            failure_reasons.push(FullGameContractFailure::P1BestResponseBelowProfile);
        }
        if p2_interval.lower() > profile_interval.upper() {
            failure_reasons.push(FullGameContractFailure::P2BestResponseAboveProfile);
        }
        if p2_interval.lower() > p1_interval.upper() {
            failure_reasons.push(FullGameContractFailure::BestResponseOrderingInconsistent);
        }
        if p1.evidence().unexplored_actions() > 0
            && p1_interval.upper() < p1.evidence().unexplored_bound().upper()
        {
            failure_reasons.push(FullGameContractFailure::P1UnexploredResponsesNotCovered);
        }
        if p2.evidence().unexplored_actions() > 0
            && p2_interval.lower() > p2.evidence().unexplored_bound().lower()
        {
            failure_reasons.push(FullGameContractFailure::P2UnexploredResponsesNotCovered);
        }

        let p1_exploitability = subtract_interval(p1_interval, profile_interval);
        let p2_exploitability = subtract_interval(profile_interval, p2_interval);
        if p1_exploitability.upper() > config.epsilon {
            failure_reasons.push(FullGameContractFailure::P1ExploitabilityExceedsEpsilon);
        }
        if p2_exploitability.upper() > config.epsilon {
            failure_reasons.push(FullGameContractFailure::P2ExploitabilityExceedsEpsilon);
        }

        let game_value = ValueInterval::new(p2_interval.lower(), p1_interval.upper()).ok();
        let nash_conv_lower = (p1_exploitability.lower() + p2_exploitability.lower())
            .next_down()
            .max(0.);
        let nash_conv_upper = (p1_exploitability.upper() + p2_exploitability.upper())
            .next_up()
            .min(2.);
        return FullGameContractAudit {
            config,
            profile_payoff: Some(profile),
            p1_best_response: Some(p1),
            p2_best_response: Some(p2),
            p1_exploitability: Some(p1_exploitability),
            p2_exploitability: Some(p2_exploitability),
            game_value,
            nash_conv_lower: Some(nash_conv_lower),
            nash_conv_upper: Some(nash_conv_upper),
            failure_reasons,
        };
    }

    FullGameContractAudit {
        config,
        profile_payoff,
        p1_best_response,
        p2_best_response,
        p1_exploitability: None,
        p2_exploitability: None,
        game_value: None,
        nash_conv_lower: None,
        nash_conv_upper: None,
        failure_reasons,
    }
}

fn subtract_interval(lhs: ValueInterval, rhs: ValueInterval) -> ValueInterval {
    // The operands are already validated in [0, 1]. Round the derived lower
    // endpoint down and the upper endpoint up so floating-point arithmetic
    // cannot make a sound interval narrower.
    ValueInterval {
        lower: (lhs.lower() - rhs.upper()).next_down().max(VALUE_MIN),
        upper: (lhs.upper() - rhs.lower()).next_up().min(VALUE_MAX),
    }
}

fn validate_observation(value: f64, index: usize) -> Result<(), ApproxError> {
    if !value.is_finite() || !(VALUE_MIN..=VALUE_MAX).contains(&value) {
        return Err(ApproxError::ObservationOutOfRange { index });
    }
    Ok(())
}

fn validate_residual(bound: f64) -> Result<(), ApproxError> {
    if !bound.is_finite() || !(VALUE_MIN..=VALUE_MAX).contains(&bound) {
        return Err(ApproxError::InvalidResidual);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn complete_trajectories(value: f64, count: usize) -> Vec<CompleteRealTrajectory> {
        (0..count)
            .map(|_| CompleteRealTrajectory::new(value).unwrap())
            .collect()
    }

    fn profile() -> FrozenProfile {
        FrozenProfile::new(11, 22).unwrap()
    }

    fn interval(lower: f64, upper: f64) -> ValueInterval {
        ValueInterval::new(lower, upper).unwrap()
    }

    fn receipt(trace_id: u64, stream_id: u64, delta: f64) -> TraceReceipt {
        TraceReceipt::new(trace_id, stream_id, 100, delta).unwrap()
    }

    fn profile_payoff(
        profile: FrozenProfile,
        lower: f64,
        upper: f64,
        trace_id: u64,
        stream_id: u64,
    ) -> ProfilePayoffInterval {
        ProfilePayoffInterval::new(
            profile,
            interval(lower, upper),
            ProfilePayoffEvidence::new(receipt(trace_id, stream_id, 0.0003)),
        )
    }

    fn best_response(
        profile: FrozenProfile,
        player: Player,
        lower: f64,
        upper: f64,
        trace_id: u64,
        stream_id: u64,
    ) -> BestResponseInterval {
        let evidence =
            BestResponseEvidence::new(receipt(trace_id, stream_id, 0.0003), 4, 4, interval(0., 0.))
                .unwrap();
        BestResponseInterval::new(profile, player, interval(lower, upper), evidence)
    }

    fn terminal_edge(value: f64) -> ResponseEdge {
        ResponseEdge::terminal(1.0, interval(value, value))
    }

    fn terminal_action(value: f64) -> ResponseAction {
        ResponseAction::complete(vec![terminal_edge(value)]).unwrap()
    }

    #[test]
    fn validates_one_global_budget_and_splits_delta_by_union_bound() {
        let config = ApproxConfig::new(0.02, 0.001, 10_000, 8);
        assert_eq!(config.validate(), Ok(config));
        assert_eq!(config.delta_for_components(100), Ok(0.00001));
        assert_eq!(
            config.delta_for_components(0),
            Err(ApproxError::ZeroComponents)
        );
    }

    #[test]
    fn deterministic_response_receipts_can_consume_zero_failure_budget() {
        let receipt = TraceReceipt::new(9, 99, 1, 0.0).unwrap();
        assert_eq!(receipt.allocated_delta(), 0.0);
    }

    #[test]
    fn rejects_invalid_contract_parameters() {
        assert_eq!(
            ApproxConfig::new(0.0, 0.001, 1, 1).validate(),
            Err(ApproxError::InvalidEpsilon)
        );
        assert_eq!(
            ApproxConfig::new(1.01, 0.001, 1, 1).validate(),
            Err(ApproxError::InvalidEpsilon)
        );
        assert_eq!(
            ApproxConfig::new(0.02, 0.0, 1, 1).validate(),
            Err(ApproxError::InvalidDelta)
        );
        assert_eq!(
            ApproxConfig::new(0.02, 1.0, 1, 1).validate(),
            Err(ApproxError::InvalidDelta)
        );
        assert_eq!(
            ApproxConfig::new(0.02, 0.001, 0, 1).validate(),
            Err(ApproxError::ZeroSamples)
        );
        assert_eq!(
            ApproxConfig::new(0.02, 0.001, 1, 0).validate(),
            Err(ApproxError::ZeroThreads)
        );
    }

    #[test]
    fn computes_the_hoeffding_radius_for_a_bounded_mean() {
        let radius = hoeffding_radius(10_000, 0.001).unwrap();
        let expected = ((2.0 / 0.001_f64).ln() / (2.0 * 10_000.0)).sqrt();
        assert!((radius - expected).abs() < 1e-15);
        assert!(radius < 0.02);

        let allocated = ApproxConfig::new(0.02, 0.001, 10_000, 1)
            .hoeffding_radius_for_components(10_000, 100)
            .unwrap();
        assert!(allocated > radius);
    }

    #[test]
    fn empirical_interval_contains_the_mean_and_has_no_residual_term() {
        let config = ApproxConfig::new(0.02, 0.001, 10_000, 4);
        let (lower, upper, radius) = empirical_mean_interval(config, 0.5, 10_000, 2).unwrap();
        assert_eq!(lower, 0.5 - radius);
        assert_eq!(upper, 0.5 + radius);
        assert!(radius > 0.0);
    }

    #[test]
    fn censored_mass_expands_the_interval_before_statistical_padding() {
        let config = ApproxConfig::new(0.02, 0.001, 100, 2);
        let (lower, upper, radius) =
            empirical_interval_with_censoring(config, 0.4, 0.6, 80, 2).unwrap();
        assert_eq!(lower, (0.4 - radius).max(0.));
        assert_eq!(upper, (0.6 + radius).min(1.));
        assert!(upper - lower > 0.2);
    }

    #[test]
    fn missing_trajectories_and_certificate_never_satisfy_the_contract() {
        let config = ApproxConfig::new(0.02, 0.001, 10_000, 4);
        let result = ApproximateResult::evaluate(config, &[], None, 1).unwrap();
        assert!(!result.contract_satisfied);
        assert_eq!(result.estimate, None);
        assert_eq!(result.trajectory_count, 0);
        assert_eq!(
            result.failure_reasons,
            vec![
                ContractFailure::MissingCompleteRealTrajectories,
                ContractFailure::MissingIndependentResidualCertificate,
            ]
        );
    }

    #[test]
    fn complete_real_trajectories_and_independent_certificate_can_satisfy() {
        let config = ApproxConfig::new(0.02, 0.001, 10_000, 4);
        let trajectories = complete_trajectories(0.5, 10_000);
        let certificate = AlgorithmicResidualCertificate::independent(0.0001).unwrap();

        let result = ApproximateResult::from_complete_real_trajectories(
            config,
            &trajectories,
            Some(certificate),
            1,
        )
        .unwrap();

        assert!(result.contract_satisfied);
        assert_eq!(result.trajectory_count, 10_000);
        assert_eq!(result.algorithmic_residual, Some(0.0001));
        assert_eq!(result.allocated_delta, Some(0.001));
        assert!(result.lower.unwrap() <= 0.5);
        assert!(result.upper.unwrap() >= 0.5);
        assert!(result.confidence_radius.unwrap() + 0.0001 <= config.epsilon);
    }

    #[test]
    fn missing_independent_certificate_keeps_the_result_uncertified() {
        let config = ApproxConfig::new(0.02, 0.001, 10_000, 4);
        let trajectories = complete_trajectories(0.5, 10_000);

        let result =
            ApproximateResult::from_complete_real_trajectories(config, &trajectories, None, 1)
                .unwrap();

        assert!(!result.contract_satisfied);
        assert_eq!(result.estimate, Some(0.5));
        assert_eq!(
            result.failure_reasons,
            vec![ContractFailure::MissingIndependentResidualCertificate]
        );
    }

    #[test]
    fn heuristic_observations_never_become_a_final_value() {
        let config = ApproxConfig::new(0.02, 0.001, 10_000, 4);
        let heuristic = TrajectoryObservation::heuristic(0.5).unwrap();
        let certificate = AlgorithmicResidualCertificate::independent(0.0).unwrap();

        let result = ApproximateResult::evaluate(
            config,
            &[heuristic],
            Some(ResidualEvidence::Independent(certificate)),
            1,
        )
        .unwrap();

        assert!(!result.contract_satisfied);
        assert_eq!(result.estimate, None);
        assert_eq!(result.lower, None);
        assert_eq!(result.upper, None);
        assert_eq!(result.trajectory_count, 0);
        assert!(result
            .failure_reasons
            .contains(&ContractFailure::HeuristicTrajectory { index: 0 }));
        assert!(result
            .failure_reasons
            .contains(&ContractFailure::MissingCompleteRealTrajectories));
    }

    #[test]
    fn heuristic_residual_never_satisfies_the_contract() {
        let config = ApproxConfig::new(0.02, 0.001, 10_000, 4);
        let trajectories = complete_trajectories(0.5, 10_000);
        let observations: Vec<_> = trajectories
            .iter()
            .copied()
            .map(TrajectoryObservation::CompleteReal)
            .collect();

        let result = ApproximateResult::evaluate(
            config,
            &observations,
            Some(ResidualEvidence::Heuristic { bound: 0.0001 }),
            1,
        )
        .unwrap();

        assert!(!result.contract_satisfied);
        assert_eq!(result.algorithmic_residual, None);
        assert!(result
            .failure_reasons
            .contains(&ContractFailure::HeuristicResidualEvidence));
    }

    #[test]
    fn insufficient_statistical_budget_is_not_marked_satisfied() {
        let config = ApproxConfig::new(0.02, 0.001, 1, 1);
        let trajectories = complete_trajectories(0.5, 1);
        let certificate = AlgorithmicResidualCertificate::independent(0.0).unwrap();

        let result = ApproximateResult::from_complete_real_trajectories(
            config,
            &trajectories,
            Some(certificate),
            100,
        )
        .unwrap();

        assert!(!result.contract_satisfied);
        assert!(result
            .failure_reasons
            .contains(&ContractFailure::TotalErrorBoundExceedsEpsilon));
    }

    #[test]
    fn rejects_out_of_range_observations_and_residuals() {
        assert_eq!(
            CompleteRealTrajectory::new(1.1),
            Err(ApproxError::ObservationOutOfRange { index: 0 })
        );

        let config = ApproxConfig::new(0.02, 0.001, 2, 1);
        assert_eq!(
            AlgorithmicResidualCertificate::independent(-0.1),
            Err(ApproxError::InvalidResidual)
        );
        assert_eq!(
            TrajectoryObservation::heuristic(f64::NAN),
            Err(ApproxError::ObservationOutOfRange { index: 0 })
        );

        let result = ApproximateResult::evaluate(
            config,
            &[TrajectoryObservation::Heuristic { value: 1.1 }],
            None,
            1,
        );
        assert_eq!(result, Err(ApproxError::ObservationOutOfRange { index: 0 }));
    }

    #[test]
    fn full_game_contract_requires_profile_and_both_best_responses() {
        let config = ApproxConfig::new(0.1, 0.001, 100, 4);
        let audit = audit_full_game_contract(config, None, None, None);

        assert!(!audit.contract_satisfied());
        assert!(audit
            .failure_reasons()
            .contains(&FullGameContractFailure::MissingProfilePayoff));
        assert!(audit
            .failure_reasons()
            .contains(&FullGameContractFailure::MissingP1BestResponse));
        assert!(audit
            .failure_reasons()
            .contains(&FullGameContractFailure::MissingP2BestResponse));
        assert!(audit.into_contract().is_err());
    }

    #[test]
    fn full_game_contract_binds_one_frozen_profile_and_three_independent_traces() {
        let config = ApproxConfig::new(0.08, 0.001, 100, 4);
        let frozen = profile();
        let profile_payoff = profile_payoff(frozen, 0.48, 0.52, 1, 101);
        let p1 = best_response(frozen, Player::P1, 0.51, 0.55, 2, 102);
        let p2 = best_response(frozen, Player::P2, 0.45, 0.49, 3, 103);

        let contract = audit_full_game_contract(config, Some(profile_payoff), Some(p1), Some(p2))
            .into_contract()
            .unwrap();

        assert_eq!(contract.profile(), frozen);
        assert_eq!(contract.p1_exploitability().lower(), 0.);
        assert!(contract.p1_exploitability().upper() >= 0.07);
        assert_eq!(contract.p2_exploitability().lower(), 0.);
        assert!(contract.p2_exploitability().upper() >= 0.07);
        assert_eq!(contract.game_value(), interval(0.45, 0.55));
        assert_eq!(contract.nash_conv_interval().0, 0.);
        assert!(contract.nash_conv_interval().1 >= 0.14);
        assert!(contract.max_exploitability_upper() >= 0.07);
        assert_eq!(contract.config(), config);
        assert_eq!(
            contract.component_receipts().map(TraceReceipt::trace_id),
            [1, 2, 3]
        );
    }

    #[test]
    fn full_game_contract_accepts_deterministic_response_traces_with_zero_delta() {
        let config = ApproxConfig::new(0.1, 0.001, 100, 4);
        let frozen = profile();
        let p1 = BestResponseInterval::new(
            frozen,
            Player::P1,
            interval(0.49, 0.53),
            BestResponseEvidence::new(receipt(2, 102, 0.0), 4, 4, interval(0.0, 0.0)).unwrap(),
        );
        let p2 = BestResponseInterval::new(
            frozen,
            Player::P2,
            interval(0.47, 0.51),
            BestResponseEvidence::new(receipt(3, 103, 0.0), 4, 4, interval(0.0, 0.0)).unwrap(),
        );
        let audit = audit_full_game_contract(
            config,
            Some(profile_payoff(frozen, 0.48, 0.52, 1, 101)),
            Some(p1),
            Some(p2),
        );

        assert!(audit.contract_satisfied());
        assert_eq!(
            audit.into_contract().unwrap().component_receipts()[1].allocated_delta(),
            0.0
        );
    }

    #[test]
    fn full_game_contract_rejects_mixed_profile_evidence() {
        let config = ApproxConfig::new(0.2, 0.001, 100, 4);
        let frozen = profile();
        let other = FrozenProfile::new(11, 23).unwrap();
        let audit = audit_full_game_contract(
            config,
            Some(profile_payoff(frozen, 0.4, 0.6, 1, 101)),
            Some(best_response(other, Player::P1, 0.4, 0.6, 2, 102)),
            Some(best_response(frozen, Player::P2, 0.4, 0.6, 3, 103)),
        );

        assert!(!audit.contract_satisfied());
        assert!(audit
            .failure_reasons()
            .contains(&FullGameContractFailure::ProfileMismatch));
        assert!(audit.into_contract().is_err());
    }

    #[test]
    fn full_game_contract_rejects_candidate_best_response_without_omitted_bound() {
        let config = ApproxConfig::new(0.5, 0.001, 100, 4);
        let frozen = profile();
        let p1_evidence =
            BestResponseEvidence::new(receipt(2, 102, 0.0003), 10, 2, interval(0., 1.)).unwrap();
        let p1 = BestResponseInterval::new(frozen, Player::P1, interval(0.4, 0.9), p1_evidence);
        let p2 = best_response(frozen, Player::P2, 0.4, 0.5, 3, 103);
        let audit = audit_full_game_contract(
            config,
            Some(profile_payoff(frozen, 0.45, 0.5, 1, 101)),
            Some(p1),
            Some(p2),
        );

        assert!(!audit.contract_satisfied());
        assert!(audit
            .failure_reasons()
            .contains(&FullGameContractFailure::P1UnexploredResponsesNotCovered));
        assert!(audit.into_contract().is_err());
    }

    #[test]
    fn full_game_contract_rejects_reused_streams_and_excess_delta() {
        let config = ApproxConfig::new(0.2, 0.001, 100, 4);
        let frozen = profile();
        let profile_receipt = receipt(1, 101, 0.0004);
        let p1_receipt = receipt(2, 101, 0.0004);
        let p2_receipt = receipt(3, 103, 0.0004);
        let p1_evidence = BestResponseEvidence::new(p1_receipt, 4, 4, interval(0., 0.)).unwrap();
        let p2_evidence = BestResponseEvidence::new(p2_receipt, 4, 4, interval(0., 0.)).unwrap();
        let audit = audit_full_game_contract(
            config,
            Some(ProfilePayoffInterval::new(
                frozen,
                interval(0.4, 0.6),
                ProfilePayoffEvidence::new(profile_receipt),
            )),
            Some(BestResponseInterval::new(
                frozen,
                Player::P1,
                interval(0.4, 0.6),
                p1_evidence,
            )),
            Some(BestResponseInterval::new(
                frozen,
                Player::P2,
                interval(0.4, 0.6),
                p2_evidence,
            )),
        );

        assert!(audit
            .failure_reasons()
            .contains(&FullGameContractFailure::SharedSampleStream));
        assert!(audit
            .failure_reasons()
            .contains(&FullGameContractFailure::TraceDeltaExceedsGlobalBudget));
        assert!(audit.into_contract().is_err());
    }

    #[test]
    fn full_game_contract_rejects_exploitability_above_epsilon() {
        let config = ApproxConfig::new(0.05, 0.001, 100, 4);
        let frozen = profile();
        let audit = audit_full_game_contract(
            config,
            Some(profile_payoff(frozen, 0.45, 0.5, 1, 101)),
            Some(best_response(frozen, Player::P1, 0.7, 0.8, 2, 102)),
            Some(best_response(frozen, Player::P2, 0.4, 0.5, 3, 103)),
        );

        assert!(!audit.contract_satisfied());
        assert!(audit
            .failure_reasons()
            .contains(&FullGameContractFailure::P1ExploitabilityExceedsEpsilon));
        assert!(audit.into_contract().is_err());
    }

    #[test]
    fn best_response_interval_must_be_consistent_with_profile_payoff() {
        let config = ApproxConfig::new(0.5, 0.001, 100, 4);
        let frozen = profile();
        let audit = audit_full_game_contract(
            config,
            Some(profile_payoff(frozen, 0.5, 0.6, 1, 101)),
            Some(best_response(frozen, Player::P1, 0.1, 0.2, 2, 102)),
            Some(best_response(frozen, Player::P2, 0.4, 0.5, 3, 103)),
        );

        assert!(audit
            .failure_reasons()
            .contains(&FullGameContractFailure::P1BestResponseBelowProfile));
        assert!(audit.into_contract().is_err());
    }

    #[test]
    fn full_game_contract_rejects_impossible_best_response_ordering() {
        let config = ApproxConfig::new(0.5, 0.001, 100, 4);
        let frozen = profile();
        let audit = audit_full_game_contract(
            config,
            Some(profile_payoff(frozen, 0.4, 0.8, 1, 101)),
            Some(best_response(frozen, Player::P1, 0.5, 0.6, 2, 102)),
            Some(best_response(frozen, Player::P2, 0.7, 0.8, 3, 103)),
        );

        assert!(audit
            .failure_reasons()
            .contains(&FullGameContractFailure::BestResponseOrderingInconsistent));
        assert!(audit.into_contract().is_err());
    }

    #[test]
    fn deterministic_response_graph_takes_max_for_p1_and_min_for_p2() {
        let root =
            ResponseNode::with_actions(2, vec![terminal_action(0.25), terminal_action(0.75)])
                .unwrap();
        let graph = ResponseIntervalGraph::new(0, vec![root]).unwrap();

        let p1 = graph.solve(Player::P1).unwrap();
        assert!(p1.interval().lower() <= 0.75);
        assert!(p1.interval().upper() >= 0.75);
        assert!(p1.is_deterministic_complete());
        assert_eq!(p1.reachable_nodes(), 1);

        let p2 = graph.solve(Player::P2).unwrap();
        assert!(p2.interval().lower() <= 0.25);
        assert!(p2.interval().upper() >= 0.25);
        assert!(p2.is_deterministic_complete());
    }

    #[test]
    fn response_evidence_is_fail_closed_until_continuations_are_expanded() {
        let unknown = ResponseAction::new(Vec::new()).unwrap();
        let graph = ResponseIntervalGraph::new(
            0,
            vec![ResponseNode::with_actions(1, vec![unknown]).unwrap()],
        )
        .unwrap();
        let evidence =
            ResponseIntervalEvidence::from_graph(&graph, Player::P1, 1, 1, vec![17, 17]).unwrap();

        assert_eq!(evidence.interval(), interval(0.0, 1.0));
        assert_eq!(evidence.unexpanded_continuation_nodes(), &[17]);
        assert_eq!(evidence.incomplete_chance_actions(), 1);
        assert!(!evidence.is_full_game_complete());
    }

    #[test]
    fn response_evidence_can_be_complete_when_the_graph_is_complete() {
        let graph = ResponseIntervalGraph::new(
            0,
            vec![ResponseNode::with_actions(1, vec![terminal_action(0.6)]).unwrap()],
        )
        .unwrap();
        let evidence =
            ResponseIntervalEvidence::from_graph(&graph, Player::P1, 1, 1, Vec::new()).unwrap();

        assert!(evidence.is_full_game_complete());
        assert_eq!(evidence.omitted_root_actions(), 0);
        assert_eq!(evidence.incomplete_graph_nodes(), 0);
    }

    #[test]
    fn response_evidence_rejects_inconsistent_root_coverage_metadata() {
        let graph = ResponseIntervalGraph::new(
            0,
            vec![ResponseNode::with_actions(1, vec![terminal_action(0.6)]).unwrap()],
        )
        .unwrap();

        assert_eq!(
            ResponseIntervalEvidence::from_graph(&graph, Player::P1, 2, 1, Vec::new()),
            Err(ResponseIntervalError::InvalidActionCoverage)
        );
    }

    #[test]
    fn response_graph_propagates_chance_intervals_through_child_states() {
        let child = ResponseNode::with_actions(
            1,
            vec![ResponseAction::complete(vec![
                ResponseEdge::terminal(0.5, interval(0.2, 0.2)),
                ResponseEdge::terminal(0.5, interval(0.8, 0.8)),
            ])
            .unwrap()],
        )
        .unwrap();
        let root = ResponseNode::with_actions(
            2,
            vec![
                ResponseAction::complete(vec![ResponseEdge::node(1.0, 1)]).unwrap(),
                terminal_action(0.3),
            ],
        )
        .unwrap();
        let graph = ResponseIntervalGraph::new(0, vec![root, child]).unwrap();

        let result = graph.solve(Player::P1).unwrap();
        assert!(result.interval().lower() <= 0.5);
        assert!(result.interval().upper() >= 0.5);
        assert_eq!(result.reachable_nodes(), 2);
        assert!(result.is_deterministic_complete());
    }

    #[test]
    fn omitted_response_actions_widen_in_the_safe_direction() {
        let root = ResponseNode::with_actions(2, vec![terminal_action(0.4)]).unwrap();
        let graph = ResponseIntervalGraph::new(0, vec![root]).unwrap();

        let p1 = graph.solve(Player::P1).unwrap();
        assert!(p1.interval().lower() <= 0.4);
        assert_eq!(p1.interval().upper(), 1.0);
        assert_eq!(p1.incomplete_nodes(), 1);
        assert!(!p1.is_deterministic_complete());

        let p2 = graph.solve(Player::P2).unwrap();
        assert_eq!(p2.interval().lower(), 0.0);
        assert!(p2.interval().upper() >= 0.4);
        assert_eq!(p2.incomplete_nodes(), 1);
    }

    #[test]
    fn unexplored_chance_mass_is_kept_in_the_interval() {
        let action =
            ResponseAction::new(vec![ResponseEdge::terminal(0.5, interval(0.8, 0.8))]).unwrap();
        let graph = ResponseIntervalGraph::new(
            0,
            vec![ResponseNode::with_actions(1, vec![action]).unwrap()],
        )
        .unwrap();

        let result = graph.solve(Player::P1).unwrap();
        assert!(result.interval().lower() <= 0.4);
        assert!(result.interval().upper() >= 0.9);
        assert_eq!(result.incomplete_chance_actions(), 1);
        assert!(!result.is_deterministic_complete());
    }

    #[test]
    fn cyclic_response_graph_is_rejected() {
        let action = ResponseAction::complete(vec![ResponseEdge::node(1.0, 0)]).unwrap();
        let graph = ResponseIntervalGraph::new(
            0,
            vec![ResponseNode::with_actions(1, vec![action]).unwrap()],
        )
        .unwrap();

        assert_eq!(
            graph.solve(Player::P1),
            Err(ResponseIntervalError::CyclicGraph)
        );
    }

    #[test]
    fn invalid_response_probabilities_are_rejected() {
        assert_eq!(
            ResponseAction::new(vec![ResponseEdge::terminal(1.1, interval(0.5, 0.5))]),
            Err(ResponseIntervalError::InvalidProbability)
        );
        assert_eq!(
            ResponseAction::complete(vec![ResponseEdge::terminal(0.5, interval(0.5, 0.5))]),
            Err(ResponseIntervalError::IncompleteChanceAction)
        );
    }
}
