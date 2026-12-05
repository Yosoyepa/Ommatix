//! The thesis use case: one transactional observation (`observe_screen`), one validated
//! action (`execute_action`) and the engine counters (`get_engine_metrics`), over the SDD
//! ports. Joins Algorithm 1 (region plan), Algorithm 2 (fusion), Algorithm 3A (appearance
//! cache), Algorithm 3B (identity registry) and the snapshot store.
//!
//! - [`observe`]: capture → region plan → detect/recognise/read the accessibility tree only
//!   in the planned regions (concurrently, ADR-0019) → reconcile and fuse → resolve icons →
//!   track → stage and commit. A failed stage publishes nothing.
//! - [`icons`]: Algorithm 3A on icon-like controls of the planned regions.
//! - [`view`]: the agent's view of the published snapshot (query filter, value redaction,
//!   pagination with a cursor bound to the snapshot).
//! - [`act`]: the action gate of SDD §2.9 and the honest delivery report.
//! - [`journal`]: `request_id` deduplication without storing typed text, per client when an
//!   action is executed on behalf of one (ADR-0039).

mod accessibility;
mod act;
mod freshness;
mod icons;
mod journal;
mod observe;
mod state_sizes;
mod view;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use ommatix_domain::fusion::FusionParams;
use ommatix_domain::identity::{AssociationPolicy, Changes, Registry};
use ommatix_domain::incremental::{PlanParams, PlanTrace, connected_components};
use ommatix_domain::snapshot::SnapshotStore;

use crate::contract::{
    ActionRequest, ActionResult, ActionTimings, EngineMetrics, EngineMode, ObservationPlan,
    ObservePage, ObserveRequest, StageTimings, TimingsSource, ToolError,
};
use crate::lease::ClientId;
use crate::ports::{
    AccessibilityProvider, Clock, FrameCapturer, OsActuator, PolicyStore, TextRecognizer,
    VisionDetector,
};

pub use freshness::{
    ActionFreshness, FreshnessProbeCounts, FreshnessProbeGroup, OccluderFallback,
    OccluderProbeCounts,
};
pub use icons::{IconResolverConfig, grey_grid};
pub use journal::{JOURNAL_CAPACITY, JOURNAL_CAPACITY_PER_CLIENT, JOURNAL_CLIENTS};

use journal::Journal;
use observe::{Measured, Published};

/// How long the engine looks for an action's visual effect after delivering it (SDD §2.9,
/// chapter 07 §7.4: the deadline of BDD-29). After delivery it captures, compares with
/// the frame captured right before delivery and, while no change shows, waits `poll` on
/// the injected [`Clock`] and captures again, until `timeout` has elapsed since delivery.
/// A change within the window is `effect_observed`; none is `indeterminate`. Only the
/// screen is read again: the input is never sent twice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerifyParams {
    /// The window after delivery. Zero: a single check right after delivery.
    pub timeout: Duration,
    /// The wait between two verification captures (at least 1 ms is used).
    pub poll: Duration,
}

impl VerifyParams {
    /// `[engine] verify_timeout_ms` of the dossier template.
    pub const DEFAULT_TIMEOUT: Duration = Duration::from_millis(500);
    /// `[engine] verify_poll_ms` of the dossier template.
    pub const DEFAULT_POLL: Duration = Duration::from_millis(50);
}

impl Default for VerifyParams {
    fn default() -> Self {
        Self {
            timeout: Self::DEFAULT_TIMEOUT,
            poll: Self::DEFAULT_POLL,
        }
    }
}

/// Whether `since` lies more than `max` before `now`, both on the injected clock. The bound
/// is inclusive: an age of exactly `max` is still within it (ADR-0025).
fn aged_out(now: Duration, since: Duration, max: Duration) -> bool {
    now.saturating_sub(since) > max
}

/// Whether evidence read at `read_at` is out of its window `horizon` after `now`: the age it
/// will have when an observation that starts at `now` and lasts `horizon` publishes it
/// (ADR-0025, point 2). A horizon of zero is [`aged_out`] at `now`; a horizon of `max` or more
/// expires every read, which is the full read of that evidence; a horizon that does not fit
/// the clock's range is at the limit, so it expires every read too.
fn expires_within(now: Duration, read_at: Duration, horizon: Duration, max: Duration) -> bool {
    horizon >= max
        || now
            .checked_add(horizon)
            .is_none_or(|at| aged_out(at, read_at, max))
}

/// Engine parameters; the defaults are the thesis's initial values
/// (`plantillas/configuracion_mvp.toml`).
#[derive(Debug, Clone, PartialEq)]
pub struct EngineConfig {
    /// ADR-0032: whole screen by default; optional OS-attested target-window group.
    pub action_freshness: ActionFreshness,
    pub action_freshness_margin_px: u32,
    /// Opaque session identifier chosen by the composition root (1..=64 chars).
    pub session_id: String,
    pub plan: PlanParams,
    pub fusion: FusionParams,
    pub association: AssociationPolicy,
    /// Algorithm 3A. `None` (the default): no icon is resolved and icon labels stay
    /// unknown.
    pub icons: Option<IconResolverConfig>,
    /// The settle window of effect verification.
    pub verify: VerifyParams,
    /// Whether detection, text recognition and the accessibility read of one observation
    /// run concurrently (SDD §2.7, ADR-0019). The evidence is the same either way; off, the
    /// stages run one after the other.
    pub concurrent_stages: bool,
    /// How old, on the injected [`Clock`], the capture of the published snapshot and the
    /// accessibility read that confirms a target may be when an action is authorised
    /// (ADR-0025). Checked at the gate and again before every real input.
    pub max_snapshot_age: Duration,
}

impl EngineConfig {
    /// `[engine] max_snapshot_age_ms` of the dossier template (ADR-0025). Wider than the
    /// first 250 ms: an agent acts seconds after it observes, and the freshness capture
    /// before each delivery still compares the screen with the snapshot.
    pub const DEFAULT_MAX_SNAPSHOT_AGE: Duration = Duration::from_millis(10_000);

    pub fn new(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            action_freshness: ActionFreshness::Screen,
            action_freshness_margin_px: 0,
            plan: PlanParams::default(),
            fusion: FusionParams::default(),
            association: AssociationPolicy::default(),
            icons: None,
            verify: VerifyParams::default(),
            concurrent_stages: true,
            max_snapshot_age: Self::DEFAULT_MAX_SNAPSHOT_AGE,
        }
    }
}

/// The ports the engine drives.
#[allow(missing_debug_implementations)] // trait objects
pub struct Ports {
    pub capturer: Box<dyn FrameCapturer>,
    pub detector: Box<dyn VisionDetector>,
    pub recognizer: Box<dyn TextRecognizer>,
    /// Accessibility evidence (ADR-0017); [`NoAccessibility`](crate::NoAccessibility) when
    /// off.
    pub accessibility: Box<dyn AccessibilityProvider>,
    pub actuator: Box<dyn OsActuator>,
    pub policy: Arc<dyn PolicyStore>,
    pub clock: Arc<dyn Clock>,
}

/// Counters reported by `get_engine_metrics`.
#[derive(Debug, Clone, Copy, Default)]
struct Counters {
    rejected_actions: u64,
    delivered_actions: u64,
}

/// Single writer of the published state (SDD §2.7).
#[allow(missing_debug_implementations)] // trait objects
pub struct Engine {
    config: EngineConfig,
    ports: Ports,
    store: SnapshotStore<Published>,
    journal: Journal,
    /// The journals of the actions executed on behalf of a client (ADR-0039, decision 11),
    /// each bounded by [`JOURNAL_CAPACITY_PER_CLIENT`]. Empty while no client is named.
    client_journals: BTreeMap<ClientId, Journal>,
    counters: Counters,
    /// Input was handed to the actuator since the last commit (whatever its outcome): the
    /// published snapshot may no longer show the screen and cannot be acted on again.
    snapshot_spent: bool,
    /// Stage durations of the last action the gate ran (`None` for a replay or a request
    /// refused before the gate).
    action_timings: Option<ActionTimings>,
    /// The identity counters of the snapshot the last purge deleted, without its tracks: the
    /// next observation builds on them, so no snapshot or target ID is issued twice.
    purged_identity: Option<Registry>,
    /// What the last committed observation measured and planned. It belongs to the published
    /// snapshot: `None` exactly when nothing has been published.
    measured: Option<Measured>,
    /// Whether each observation also keeps the numbers behind its plan ([`PlanTrace`]). Off
    /// unless the composition root asks; no request of a client can turn it on.
    trace_plan: bool,
}

impl Engine {
    pub fn new(config: EngineConfig, ports: Ports) -> Self {
        Self {
            config,
            ports,
            store: SnapshotStore::new(),
            journal: Journal::new(JOURNAL_CAPACITY),
            client_journals: BTreeMap::new(),
            counters: Counters::default(),
            snapshot_spent: false,
            action_timings: None,
            purged_identity: None,
            measured: None,
            trace_plan: false,
        }
    }

    /// Deletes the engine's state and cache (chapter 08 §8.4): the published snapshot with its
    /// tracks, evidence, icon labels and timings, the committed base frame (overwritten when
    /// nothing else holds it), the pending regions and the request journal, every client's
    /// included. Nothing is published until the next observation, and actions are refused
    /// until then.
    ///
    /// Kept: the configuration and the operator's files, which are not the engine's state, and
    /// the identity counters (session, geometry epoch, snapshot and target counters), so that
    /// no snapshot or target identifier is ever issued again. Those are numbers, not screen
    /// content; the action counters of `get_engine_metrics` are kept too.
    pub fn purge(&mut self) {
        if let Some(published) = self.store.purge() {
            self.purged_identity = Some(published.registry.purged());
        }
        self.journal = Journal::new(JOURNAL_CAPACITY);
        self.client_journals.clear();
        self.action_timings = None;
        self.measured = None;
    }

    /// Honours the operator's purge request (SEC-07, chapter 08 §8.4, `[safety] purge_file`).
    /// The adapter calls it at a request boundary, before it handles the next request and
    /// never while one is in progress, so a request always runs on the state it started
    /// with. When the policy reports a request, this purges as the end of the session does and
    /// then tells the policy the request is done. Without a request it changes nothing.
    pub fn honour_purge_request(&mut self) {
        if self.ports.policy.purge_requested() {
            self.purge();
            self.ports.policy.purge_done();
        }
    }

    pub fn session_id(&self) -> &str {
        &self.config.session_id
    }

    /// Captures, plans, detects, recognises and reads accessibility evidence only in the
    /// planned regions, fuses, tracks and commits a new snapshot; or, with a cursor, pages the
    /// snapshot the cursor names.
    pub fn observe_screen(&mut self, request: &ObserveRequest) -> Result<ObservePage, ToolError> {
        view::check_request(request)?;
        if let Some(cursor) = &request.cursor {
            return self.next_page(request, cursor);
        }
        self.observe()?;
        // The response is built after the publication: its time is the observation's
        // `response_build` (ADR-0024), reported by this page and by every later page of it.
        let clock = self.ports.clock.clone();
        let started = clock.now();
        let mut page = self.first_page(request)?;
        let response_build = clock.now().saturating_sub(started);
        if let Some(measured) = self.measured.as_mut() {
            measured.timings.response_build = Some(response_build);
        }
        page.timings.response_build = Some(response_build);
        Ok(page)
    }

    /// Validates and (dry-run by default) performs one action on a target by ID.
    pub fn execute_action(&mut self, request: &ActionRequest) -> ActionResult {
        self.act(None, request)
    }

    /// [`Engine::execute_action`] on behalf of `client` (ADR-0039, decision 11): the same gate
    /// and the same report, journaled under the pair of `client` and the `request_id`. Another
    /// client, or [`Engine::execute_action`], may use the same `request_id` without replaying
    /// this result; a retry by `client` replays it and delivers nothing new. The results of
    /// `client` that reported no input are bounded by [`JOURNAL_CAPACITY_PER_CLIENT`], and only
    /// `client`'s own are ever forgotten to keep that bound.
    ///
    /// It checks no lease and no grant: the caller decides who may call it, and applies the
    /// client's grant through the policy store
    /// ([`GrantedPolicy`](crate::grant::GrantedPolicy), ADR-0040).
    pub fn execute_action_for(
        &mut self,
        client: ClientId,
        request: &ActionRequest,
    ) -> ActionResult {
        self.act(Some(client), request)
    }

    /// Forgets every journal entry of `client` (ADR-0039, decision 10): a client that left
    /// cannot retry, and a new connection is a new client. The entries of other clients and of
    /// [`Engine::execute_action`], the published snapshot and the registry are untouched.
    pub fn forget_client(&mut self, client: ClientId) {
        self.client_journals.remove(&client);
    }

    /// Whether the journal of `client` holds `request_id`, whatever the arguments it was
    /// recorded with (ADR-0039, decision 11). An action of `client` with that identifier is
    /// answered from the journal, as a replay of the stored result or as `REQUEST_CONFLICT`,
    /// and never reaches the gate or the actuator, so the broker passes a client's own retry to
    /// the engine even when that client does not hold the input lease. It looks at no other
    /// client's journal and at none of the actions executed on behalf of no client, and changes
    /// nothing.
    pub fn knows_request(&self, client: ClientId, request_id: &str) -> bool {
        self.client_journals
            .get(&client)
            .is_some_and(|journal| journal.contains(request_id))
    }

    /// Marks the published snapshot as spent, as a delivery does (ADR-0039, decision 7): until
    /// the next observation, the gate refuses every action that cites it with
    /// `STALE_SNAPSHOT`, dry runs included. Called when the lease passes to another client
    /// ([`LeaseChange::spend_snapshot`](crate::lease::LeaseChange::spend_snapshot)), so that the
    /// new holder observes before it acts. With nothing published it does nothing.
    pub fn spend_snapshot(&mut self) {
        if self.store.published().is_some() {
            self.snapshot_spent = true;
        }
    }

    pub fn engine_metrics(&self) -> EngineMetrics {
        let observed = self.store.revision() > 0;
        EngineMetrics {
            mode: if self.ports.actuator.is_live() {
                EngineMode::Native
            } else {
                EngineMode::Simulation
            },
            observations: self.store.revision(),
            rejected_actions: self.counters.rejected_actions,
            delivered_actions: self.counters.delivered_actions,
            pending_regions: connected_components(self.store.pending_dirty()).len() as u64,
            models_loaded: self.ports.detector.models_loaded(),
            timings_source: if observed {
                TimingsSource::RuntimeMonotonic
            } else {
                TimingsSource::NotMeasured
            },
        }
    }

    /// Timings of the last committed observation, for MCP `_meta`.
    pub fn last_timings(&self) -> Option<StageTimings> {
        self.measured.as_ref().map(|m| m.timings)
    }

    /// What the last committed observation planned, for MCP `_meta` and the research record.
    pub fn last_plan(&self) -> Option<ObservationPlan> {
        self.measured.as_ref().map(|m| m.plan.clone())
    }

    /// Asks each following observation to keep the numbers behind its plan, for
    /// [`Engine::last_plan_trace`]. For the operator's own diagnostics (`demo --plan-trace`):
    /// the plan, the snapshot and every response are the same with it on or off, and only the
    /// composition root can call this.
    pub fn set_plan_trace(&mut self, on: bool) {
        self.trace_plan = on;
    }

    /// What the planner saw in the last committed observation: counts and areas, never a
    /// pixel, a label or a coordinate. `None` before the first observation, after a purge, and
    /// when that observation ran with the trace off. Not part of the MCP contract.
    pub fn last_plan_trace(&self) -> Option<&PlanTrace> {
        self.measured.as_ref().and_then(|m| m.plan_trace.as_ref())
    }

    /// Whether the accessibility evidence of the published snapshot is complete: `false`
    /// while a bounded read left regions the next observation will read again. `None`
    /// before the first observation. For MCP `_meta`.
    pub fn accessibility_complete(&self) -> Option<bool> {
        self.store
            .published()
            .map(|p| p.accessibility_gaps.is_empty())
    }

    /// Why the tracks of the published snapshot retired in the observation that published it
    /// (ADR-0026): codes only, never a label, a discriminant or a box. `None` before the
    /// first observation.
    pub fn last_identity_changes(&self) -> Option<&Changes> {
        self.store.published().map(|p| &p.changes)
    }

    /// Stage durations of the last `execute_action` the gate ran, for MCP `_meta`. `None`
    /// when that call was a replay of an earlier `request_id` or was refused before the
    /// gate (arguments, `request_id` conflict).
    pub const fn last_action_timings(&self) -> Option<ActionTimings> {
        self.action_timings
    }
}
