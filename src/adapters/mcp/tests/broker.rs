//! The broker (ADR-0039, ADR-0040): several MCP connections on one engine under one input lease
//! and each client's grant. Every behaviour that is on the wire is driven through real MCP
//! messages on the broker's connections, on the simulated desktop, with a manual clock and fixed
//! seeds. Nothing injects real input and nothing captures a screen.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll};
use std::thread;
use std::time::Duration;

use common::{call, call_ok, error_code, modern_meta};
use ommatix_adapter_mcp::{
    Admission, Broker, BrokerConnection, BrokerError, BrokerState, Connection,
    DEFAULT_MAX_MESSAGE_BYTES, LEASE_META_KEY, MAX_SPENT_TICKETS, McpConfig, McpServer,
    Reservation, TICKET_MAX_LEN, TICKET_MIN_LEN,
};
use ommatix_adapter_sim::fixture::{FixtureActuator, FixtureCapturer};
use ommatix_adapter_sim::{FixtureDesktop, FixtureScene, confirmed};
use ommatix_application::contract::{ActionKindName, ValidatedAction};
use ommatix_application::lease::{
    Acquired, ClientId, LeaseChange, LeaseRefusal, Released, Standing,
};
use ommatix_application::{
    AccessibilityProvider, AccessibleElement, AccessiblePatterns, AccessibleRead, CapturedFrame,
    Clock, DeliveryReceipt, Engine, EngineConfig, FrameCapturer, Grant, GrantStore, LeaseTable,
    LocalPolicy, ManualClock, NoAccessibility, OsActuator, PolicyStore, PortError, Ports,
    TopLevelWindow, WindowOpacity, WindowPin,
};
use ommatix_domain::bbox::BBox;
use ommatix_domain::fusion::Role;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

const SESSION: &str = "broker-session";
/// The application the live test actuator attests and the operator allows.
const APP: &str = "broker-test-app";
/// The screen's text: distinctive words that no refusal may quote.
const BUTTON: &str = "Zephyrquartz";
const FIELD_LABEL: &str = "Vermilionthistle";
const FIELD_VALUE: &str = "Obsidianmarrow";
const FREE_TEXT: &str = "Saffronglacier";
const SCREEN_TEXT: [&str; 4] = [BUTTON, FIELD_LABEL, FIELD_VALUE, FREE_TEXT];
/// The lease term of the tests.
const TERM: Duration = Duration::from_secs(2);
/// `[engine] max_snapshot_age_ms` by default (ADR-0025).
const MAX_AGE: Duration = EngineConfig::DEFAULT_MAX_SNAPSHOT_AGE;

// ---- the world: the simulated desktop, the operator and a live test actuator ----

fn bx(x0: f64, y0: f64, x1: f64, y1: f64) -> BBox {
    BBox::new(x0, y0, x1, y1).expect("test boxes are valid")
}

/// A window with a button, a labelled input field that holds a value and a free text.
fn scene() -> FixtureScene {
    let mut scene = FixtureScene::new(320, 200);
    scene.add_control(confirmed(Role::Button, bx(10.0, 10.0, 130.0, 40.0)));
    scene.add_word(BUTTON, bx(15.0, 15.0, 125.0, 35.0));
    scene.add_word(FIELD_LABEL, bx(10.0, 50.0, 160.0, 65.0));
    scene.add_control(confirmed(Role::Input, bx(10.0, 70.0, 220.0, 100.0)));
    scene.add_word(FIELD_VALUE, bx(15.0, 75.0, 215.0, 95.0));
    scene.add_word(FREE_TEXT, bx(180.0, 120.0, 310.0, 140.0));
    scene
}

/// The operator's policy: live input to the test application, values allowed.
fn live_policy() -> LocalPolicy {
    LocalPolicy {
        actuation_enabled: true,
        include_values: true,
        allowed_applications: vec![APP.to_owned()],
        ..LocalPolicy::default()
    }
}

/// The operator's store: the policy, the stop and the purge file, switched by the test.
struct Operator {
    policy: Mutex<LocalPolicy>,
    purge: AtomicBool,
}

impl Operator {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            policy: Mutex::new(live_policy()),
            purge: AtomicBool::new(false),
        })
    }

    fn policy(&self) -> MutexGuard<'_, LocalPolicy> {
        self.policy.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set_stopped(&self, stopped: bool) {
        self.policy().stopped = stopped;
    }

    fn request_purge(&self) {
        self.purge.store(true, Ordering::SeqCst);
    }

    fn purge_pending(&self) -> bool {
        self.purge.load(Ordering::SeqCst)
    }
}

impl PolicyStore for Operator {
    fn current(&self) -> LocalPolicy {
        self.policy().clone()
    }

    fn purge_requested(&self) -> bool {
        self.purge_pending()
    }

    fn purge_done(&self) {
        self.purge.store(false, Ordering::SeqCst);
    }
}

/// The desktop's capturer, counting captures.
struct Counted(FixtureCapturer, Arc<AtomicUsize>);

impl FrameCapturer for Counted {
    fn name(&self) -> &'static str {
        self.0.name()
    }

    fn capture(&mut self) -> Result<CapturedFrame, PortError> {
        self.1.fetch_add(1, Ordering::SeqCst);
        self.0.capture()
    }
}

/// The desktop's actuator made live: it attests the test application and reports every event
/// inserted. What it is handed is recorded by the simulated desktop and goes nowhere else.
struct Live {
    inner: FixtureActuator,
    fail: Arc<AtomicBool>,
    /// The OS inserts fewer events than were submitted: `indeterminate`, not delivered.
    short: Arc<AtomicBool>,
    /// `type` in two phases (ADR-0018), with the accessibility provider of [`Focus`].
    phases: Option<Arc<Phases>>,
}

/// What a two-phase `type` did: its focusing clicks are handed to the simulated desktop as one
/// action each, and its key phases are counted here.
#[derive(Default)]
struct Phases {
    keys: AtomicUsize,
    /// Keyboard-focus reads answered so far.
    polls: AtomicUsize,
    /// The read from which focus is reported on the input field; `usize::MAX` never.
    focus_from: AtomicUsize,
}

impl Live {
    fn receipt(&self) -> DeliveryReceipt {
        let short = self.short.load(Ordering::SeqCst);
        DeliveryReceipt {
            submitted: 2,
            inserted: if short { 1 } else { 2 },
        }
    }
}

/// The accessibility provider of a two-phase world: no elements, and keyboard focus on the
/// scene's input field from the read [`Phases::focus_from`] on. Each read is one poll of the
/// engine's focus wait, which sleeps on the manual clock between reads.
struct Focus(Arc<Phases>);

impl AccessibilityProvider for Focus {
    fn name(&self) -> &'static str {
        "broker-test-focus"
    }

    fn snapshot(&mut self, _: &[BBox]) -> Result<AccessibleRead, PortError> {
        Ok(AccessibleRead::complete(Vec::new()))
    }

    fn reads_keyboard_focus(&self) -> bool {
        true
    }

    fn keyboard_focus(&mut self) -> Result<Option<AccessibleElement>, PortError> {
        let read = self.0.polls.fetch_add(1, Ordering::SeqCst);
        if read < self.0.focus_from.load(Ordering::SeqCst) {
            return Ok(None);
        }
        Ok(Some(AccessibleElement {
            bbox: bx(10.0, 70.0, 220.0, 100.0),
            role: Role::Input,
            name: String::new(),
            enabled: true,
            offscreen: false,
            password: false,
            patterns: AccessiblePatterns {
                editable_value: true,
                ..AccessiblePatterns::default()
            },
            native: None,
        }))
    }
}

impl OsActuator for Live {
    fn name(&self) -> &'static str {
        "broker-test-live"
    }

    fn is_live(&self) -> bool {
        true
    }

    fn foreground_application(&self) -> Option<String> {
        Some(APP.to_owned())
    }

    fn foreground_window(&self) -> Option<TopLevelWindow> {
        self.inner.foreground_window()
    }

    fn window_at(&self, point: (f64, f64)) -> Option<TopLevelWindow> {
        self.inner.window_at(point)
    }

    fn top_level_windows(&self) -> Option<Vec<TopLevelWindow>> {
        self.inner.top_level_windows()
    }

    fn window_opacity(&self, window: &TopLevelWindow) -> Option<WindowOpacity> {
        self.inner.window_opacity(window)
    }

    fn deliver(&mut self, action: &ValidatedAction) -> Result<DeliveryReceipt, PortError> {
        assert!(
            !self.fail.load(Ordering::SeqCst),
            "the test actuator fails while the broker holds its lock"
        );
        self.inner.deliver(action)?;
        if self.short.load(Ordering::SeqCst) {
            return Ok(self.receipt());
        }
        Ok(DeliveryReceipt {
            submitted: 1,
            inserted: 1,
        })
    }

    fn delivers_in_phases(&self) -> bool {
        self.phases.is_some()
    }

    fn deliver_focus_click(
        &mut self,
        action: &ValidatedAction,
    ) -> Result<DeliveryReceipt, PortError> {
        self.inner.deliver(action)?;
        Ok(self.receipt())
    }

    fn deliver_keys(&mut self, _action: &ValidatedAction) -> Result<DeliveryReceipt, PortError> {
        let phases = self.phases.as_ref().expect("a two-phase world");
        phases.keys.fetch_add(1, Ordering::SeqCst);
        Ok(self.receipt())
    }
}

/// One simulated desktop with its clock, operator and counters.
struct World {
    desktop: FixtureDesktop,
    clock: Arc<ManualClock>,
    operator: Arc<Operator>,
    captures: Arc<AtomicUsize>,
    fail: Arc<AtomicBool>,
    /// The OS inserts fewer events than were submitted ([`Live::receipt`]).
    short: Arc<AtomicBool>,
    /// A two-phase `type` with keyboard focus reported by [`Focus`]; `None` for one phase.
    phases: Option<Arc<Phases>>,
}

impl World {
    fn new() -> Self {
        Self::with_scene(scene())
    }

    fn with_scene(scene: FixtureScene) -> Self {
        let clock = Arc::new(ManualClock::new());
        Self {
            desktop: FixtureDesktop::new(scene, clock.clone()),
            clock,
            operator: Operator::new(),
            captures: Arc::default(),
            fail: Arc::default(),
            short: Arc::default(),
            phases: None,
        }
    }

    /// A world whose `type` goes in two phases, with keyboard focus on the input field from the
    /// focus read `focus_from` on (`usize::MAX`: never).
    fn phased(focus_from: usize) -> Self {
        let phases = Phases::default();
        phases.focus_from.store(focus_from, Ordering::SeqCst);
        Self {
            phases: Some(Arc::new(phases)),
            ..Self::new()
        }
    }

    fn phases(&self) -> &Phases {
        self.phases.as_deref().expect("a two-phase world")
    }

    fn ports(&self) -> Ports {
        Ports {
            capturer: Box::new(Counted(self.desktop.capturer(), self.captures.clone())),
            detector: Box::new(self.desktop.detector()),
            recognizer: Box::new(self.desktop.recognizer()),
            accessibility: match &self.phases {
                Some(phases) => Box::new(Focus(phases.clone())),
                None => Box::new(NoAccessibility),
            },
            actuator: Box::new(Live {
                inner: self.desktop.actuator(),
                fail: self.fail.clone(),
                short: self.short.clone(),
                phases: self.phases.clone(),
            }),
            policy: self.operator.clone(),
            clock: self.clock.clone(),
        }
    }

    fn broker(&self, config: McpConfig, max_clients: usize) -> Broker {
        Broker::new(
            EngineConfig::new(SESSION),
            self.ports(),
            config,
            TERM,
            max_clients,
        )
        .expect("a valid broker")
    }

    /// A broker that asks `grants` for the grant of every client admitted by a ticket.
    fn ticket_broker(&self, grants: Arc<dyn GrantStore>, max_clients: usize) -> Broker {
        self.ticket_broker_with(McpConfig::default(), grants, max_clients)
    }

    fn ticket_broker_with(
        &self,
        config: McpConfig,
        grants: Arc<dyn GrantStore>,
        max_clients: usize,
    ) -> Broker {
        Broker::with_grant_store(
            EngineConfig::new(SESSION),
            self.ports(),
            config,
            TERM,
            max_clients,
            grants,
        )
        .expect("a valid broker")
    }

    /// The stdio server over the same kind of desktop.
    fn server(&self, config: McpConfig) -> McpServer {
        McpServer::new(
            Engine::new(EngineConfig::new(SESSION), self.ports()),
            config,
        )
    }

    /// The input events the actuator was handed.
    fn events(&self) -> usize {
        self.desktop.handed_actions().len()
    }

    fn captures(&self) -> usize {
        self.captures.load(Ordering::SeqCst)
    }

    fn advance(&self, by: Duration) {
        self.clock.advance(by);
    }
}

struct Rig {
    world: World,
    broker: Broker,
}

fn rig() -> Rig {
    let world = World::new();
    let broker = world.broker(McpConfig::default(), 8);
    Rig { world, broker }
}

impl Rig {
    fn connect(&self, grant: Option<Grant>) -> BrokerConnection {
        self.broker.connect(grant).expect("the client is admitted")
    }

    fn engine_sizes(&self) -> BTreeMap<&'static str, usize> {
        self.broker
            .retained()
            .expect("the broker is available")
            .engine
    }
}

// ---- grants ----

fn grant(deliver_input: bool, read_values: bool) -> Grant {
    Grant {
        applications: BTreeSet::from([APP.to_owned()]),
        deliver_input,
        read_values,
        ..Grant::default()
    }
}

/// Everything the operator's policy allows.
fn full() -> Grant {
    grant(true, true)
}

/// Reads values, delivers nothing.
fn reader() -> Grant {
    grant(false, true)
}

/// Delivers, reads no values.
fn blind() -> Grant {
    grant(true, false)
}

/// Everything, but for another application than the one in front.
fn elsewhere() -> Grant {
    Grant {
        applications: BTreeSet::from(["another-app".to_owned()]),
        deliver_input: true,
        read_values: true,
        ..Grant::default()
    }
}

// ---- tickets and the operator's grants by ticket ----

/// A ticket of the exact form (ADR-0043, decision 9): 43 base64url characters, distinct for
/// each `n`, with a distinctive prefix that the leak checks search for.
fn ticket(n: u64) -> String {
    format!("Qv7-Tkt_{n:035}")
}

fn sha256(ticket: &str) -> [u8; 32] {
    Sha256::digest(ticket.as_bytes()).into()
}

/// The operator's grants by ticket hash, changed by the test between calls. It counts every
/// question and can be made to panic.
#[derive(Default)]
struct Grants {
    listed: Mutex<BTreeMap<[u8; 32], Grant>>,
    asks: AtomicUsize,
    panics: AtomicBool,
    /// Every hash it was asked about.
    asked: Mutex<Vec<[u8; 32]>>,
}

impl Grants {
    fn listed(&self) -> MutexGuard<'_, BTreeMap<[u8; 32], Grant>> {
        self.listed.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Lists `grant` for `ticket`, or withdraws what is listed for it.
    fn set(&self, ticket: &str, grant: Option<Grant>) {
        match grant {
            Some(grant) => self.listed().insert(sha256(ticket), grant),
            None => self.listed().remove(&sha256(ticket)),
        };
    }

    fn asks(&self) -> usize {
        self.asks.load(Ordering::SeqCst)
    }
}

impl GrantStore for Grants {
    fn grant(&self, ticket_sha256: &[u8; 32]) -> Option<Grant> {
        self.asks.fetch_add(1, Ordering::SeqCst);
        self.asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(*ticket_sha256);
        assert!(
            !self.panics.load(Ordering::SeqCst),
            "the test's grant store fails"
        );
        self.listed().get(ticket_sha256).cloned()
    }
}

// ---- MCP on a broker connection ----

fn observe_with(conn: &mut BrokerConnection, arguments: Value) -> Value {
    call_ok(conn.connection(), 1, "observe_screen", arguments)
}

/// An observation's `structuredContent`.
fn observe(conn: &mut BrokerConnection) -> Value {
    observe_with(conn, json!({}))["structuredContent"].clone()
}

fn element<'a>(page: &'a Value, role: &str) -> &'a Value {
    page["elements"]
        .as_array()
        .expect("a page")
        .iter()
        .find(|e| e["role"] == role)
        .unwrap_or_else(|| panic!("no {role} in {page}"))
}

/// A click on the button of `page`.
fn click(page: &Value, request_id: &str, live: bool) -> Value {
    target(page, "button", request_id, live)
}

fn target(page: &Value, role: &str, request_id: &str, live: bool) -> Value {
    let element = element(page, role);
    json!({
        "request_id": request_id,
        "session_id": page["session_id"],
        "snapshot_id": page["snapshot_id"],
        "geometry_epoch": page["geometry_epoch"],
        "target_id": element["target_id"],
        "expected_revision": element["revision"],
        "action": "click",
        "dry_run": !live
    })
}

/// An action's whole tool result.
fn act_result(conn: &mut BrokerConnection, arguments: Value) -> Value {
    call_ok(conn.connection(), 1, "execute_action", arguments)
}

/// An action's `structuredContent`.
fn act(conn: &mut BrokerConnection, arguments: Value) -> Value {
    act_result(conn, arguments)["structuredContent"].clone()
}

fn metrics(conn: &mut BrokerConnection) -> Value {
    call_ok(conn.connection(), 1, "get_engine_metrics", json!({}))["structuredContent"].clone()
}

fn code(structured: &Value) -> Option<&str> {
    structured["error"]["code"].as_str()
}

fn delivered(structured: &Value) -> bool {
    structured["input_delivered"] == true
}

/// A refusal before the gate for want of the lease.
fn refused_without_lease(structured: &Value) -> bool {
    code(structured) == Some("POLICY_DENIED")
        && structured["status"] == "rejected"
        && !delivered(structured)
        && structured["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("input lease"))
}

fn value_of(page: &Value) -> Option<&str> {
    element(page, "input")["text"].as_str()
}

// ---- 1. a delivery spends the snapshot for every client ----

#[test]
fn it_09_after_one_clients_delivery_another_clients_action_on_that_snapshot_is_stale() {
    let rig = rig();
    let mut a = rig.connect(Some(full()));
    let mut b = rig.connect(Some(full()));
    let page = observe(&mut a);
    assert_eq!(observe(&mut b)["snapshot_id"], page["snapshot_id"]);

    assert!(delivered(&act(&mut a, click(&page, "a1", true))));
    assert_eq!(rig.world.events(), 1);

    let dry = act(&mut b, click(&page, "b1", false));
    assert_eq!(code(&dry), Some("STALE_SNAPSHOT"), "{dry}");
    a.release().expect("a holds the lease");
    assert!(matches!(b.acquire(), Ok(Acquired::Granted { .. })));
    let live = act(&mut b, click(&page, "b2", true));
    assert_eq!(code(&live), Some("STALE_SNAPSHOT"), "{live}");
    assert!(!delivered(&live));
    assert_eq!(
        rig.world.events(),
        1,
        "the simulated actuator recorded nothing"
    );
}

// ---- 2. while another client holds the lease, a non-holder is served the published page ----

#[test]
fn it_10_a_non_holders_observation_is_the_published_page_and_moves_nothing() {
    let rig = rig();
    let mut a = rig.connect(Some(full()));
    let mut b = rig.connect(Some(full()));
    let holder = observe_with(&mut a, json!({ "include_values": true }));
    let observations = metrics(&mut a)["observations"].clone();
    let captures = rig.world.captures();

    let served = observe_with(&mut b, json!({ "include_values": true }));
    assert_eq!(served["structuredContent"], holder["structuredContent"]);
    let keys = |r: &Value| -> BTreeSet<String> {
        r["_meta"].as_object().unwrap().keys().cloned().collect()
    };
    assert_eq!(keys(&served), keys(&holder), "the same _meta keys");
    // That the page is shared is said only in `_meta`; its age is also the page's own `age_ms`
    // in `structuredContent`, which `io.ommatix/lease` repeats (ADR-0039; decision D30).
    assert_eq!(
        holder["_meta"][LEASE_META_KEY],
        json!({ "state": "holder", "number": 1, "position": null, "shared": false,
                "age_ms": null })
    );
    assert_eq!(
        served["_meta"][LEASE_META_KEY],
        json!({ "state": "none", "number": null, "position": null, "shared": true,
                "age_ms": 0 })
    );
    for key in ["shared", LEASE_META_KEY] {
        assert!(
            !served["structuredContent"].to_string().contains(key),
            "{key}"
        );
        assert!(!served["content"].to_string().contains(key), "{key}");
    }
    assert_eq!(rig.world.captures(), captures, "nothing is captured");
    assert_eq!(metrics(&mut b)["observations"], observations);

    let page = holder["structuredContent"].clone();
    assert!(delivered(&act(&mut a, click(&page, "a1", true))));
    assert_eq!(rig.world.events(), 1);
}

// ---- 3. no lease, no input, no screen text ----

#[test]
fn it_11_a_live_action_without_the_lease_delivers_nothing_and_quotes_no_screen_text() {
    let rig = rig();
    let mut a = rig.connect(Some(full()));
    let mut b = rig.connect(Some(full()));
    let page = observe_with(&mut a, json!({ "include_values": true }))["structuredContent"].clone();
    for text in SCREEN_TEXT {
        assert!(page.to_string().contains(text), "the screen shows {text}");
    }
    let page = observe_with(&mut b, json!({ "include_values": true }))["structuredContent"].clone();
    let agent_text = "agent-chosen-id";
    let arguments = target(&page, "input", agent_text, true);
    let response = call(b.connection(), 7, "execute_action", arguments.clone());
    let structured = &response["result"]["structuredContent"];
    assert!(refused_without_lease(structured), "{response}");
    assert_eq!(rig.world.events(), 0, "no input event");
    let whole = response.to_string();
    for text in SCREEN_TEXT {
        assert!(!whole.contains(text), "{text} in {whole}");
    }
    let message = structured["error"]["message"].as_str().unwrap();
    assert!(!message.contains(agent_text), "{message}");

    // Nothing was recorded for b: once it holds the lease, the same request identifier on a
    // new page is a new request (a recorded one would be a REQUEST_CONFLICT) and delivers.
    a.release().unwrap();
    assert!(matches!(b.acquire(), Ok(Acquired::Granted { .. })));
    let page = observe(&mut b);
    assert!(delivered(&act(
        &mut b,
        target(&page, "input", agent_text, true)
    )));
}

// ---- 4. the term ends ----

#[test]
fn it_12_when_the_term_ends_and_another_client_acquires_the_former_holder_is_refused() {
    let rig = rig();
    let mut a = rig.connect(Some(full()));
    let mut b = rig.connect(Some(full()));
    let page = observe(&mut a);
    assert_eq!(b.acquire(), Ok(Acquired::Queued { position: 1 }));
    rig.world.advance(TERM);

    let refused = act(&mut a, click(&page, "a1", true));
    assert!(refused_without_lease(&refused), "{refused}");
    // The lease passed to b and spent the page: b observes before it acts.
    let stale = act(&mut b, click(&page, "b1", true));
    assert_eq!(code(&stale), Some("STALE_SNAPSHOT"), "{stale}");
    let fresh = observe(&mut b);
    assert_ne!(fresh["snapshot_id"], page["snapshot_id"]);
    assert!(delivered(&act(&mut b, click(&fresh, "b2", true))));
    assert_eq!(rig.world.events(), 1);
}

// ---- 5. a disconnect, the stop and a purge end the lease ----

#[test]
fn it_13_the_holder_disconnecting_ends_the_lease() {
    let rig = rig();
    let a = rig.connect(Some(full()));
    let mut b = rig.connect(Some(full()));
    let mut c = rig.connect(Some(full()));
    assert_eq!(b.acquire(), Ok(Acquired::Queued { position: 1 }));
    a.close();
    let page = observe(&mut b);
    assert!(delivered(&act(&mut b, click(&page, "b1", true))));
    let page = observe(&mut b);
    assert!(refused_without_lease(&act(
        &mut c,
        click(&page, "c1", true)
    )));
}

#[test]
fn it_13_the_operators_stop_ends_the_lease_and_refuses_every_delivery_whoever_holds_it() {
    let rig = rig();
    let mut a = rig.connect(Some(full()));
    let mut b = rig.connect(Some(full()));
    let page = observe(&mut a);
    rig.world.operator.set_stopped(true);
    let _ = metrics(&mut b);
    rig.world.operator.set_stopped(false);
    assert!(refused_without_lease(&act(
        &mut a,
        click(&page, "a1", true)
    )));
    assert!(
        matches!(a.acquire(), Ok(Acquired::Granted { .. })),
        "a new lease"
    );
    rig.world.operator.set_stopped(true);
    for (conn, id) in [(&mut a, "a2"), (&mut b, "b2")] {
        let _ = conn.acquire();
        let page = observe(conn);
        let refused = act(conn, click(&page, id, true));
        assert_eq!(code(&refused), Some("POLICY_DENIED"), "{refused}");
    }
    drop(b);
    // A sole client holds the lease implicitly: the gate refuses it under the stop.
    let page = observe(&mut a);
    let refused = act(&mut a, click(&page, "a3", true));
    assert_eq!(code(&refused), Some("POLICY_DENIED"));
    assert!(
        !refused_without_lease(&refused),
        "the gate's own refusal: {refused}"
    );
    assert_eq!(rig.world.events(), 0);
    rig.world.operator.set_stopped(false);
}

#[test]
fn it_13_an_operator_purge_honoured_at_the_next_request_ends_the_lease() {
    let rig = rig();
    let mut a = rig.connect(Some(full()));
    let mut b = rig.connect(Some(full()));
    let page = observe(&mut a);
    rig.world.operator.request_purge();
    let refused = act(&mut a, click(&page, "a1", true));
    assert!(
        !rig.world.operator.purge_pending(),
        "the purge was honoured"
    );
    assert!(refused_without_lease(&refused), "{refused}");
    assert_eq!(rig.engine_sizes()["snapshots"], 0);
    assert!(
        matches!(a.acquire(), Ok(Acquired::Granted { .. })),
        "a new lease"
    );
    let page = observe(&mut a);
    assert!(delivered(&act(&mut a, click(&page, "a2", true))));
    let _ = observe(&mut b);
    assert_eq!(rig.world.events(), 1);
}

// ---- 6. grants ----

#[test]
fn it_14_a_client_without_a_grant_observes_without_values_and_its_live_attempt_is_refused() {
    // Alone: it holds the lease implicitly, and still delivers nothing.
    let rig = rig();
    let mut alone = rig.connect(None);
    let page =
        observe_with(&mut alone, json!({ "include_values": true }))["structuredContent"].clone();
    assert_eq!(value_of(&page), None, "no values");
    let refused = act(&mut alone, click(&page, "n1", true));
    assert_eq!(code(&refused), Some("POLICY_DENIED"), "{refused}");
    assert!(
        !refused_without_lease(&refused),
        "refused at the gate: {refused}"
    );
    let dry = act(&mut alone, click(&page, "n2", false));
    assert_eq!(dry["status"], "simulated", "a dry run is not live input");

    // With others, as the holder.
    let mut other = rig.connect(Some(full()));
    assert_eq!(alone.acquire(), Ok(Acquired::Renewed { number: 1 }));
    let page =
        observe_with(&mut alone, json!({ "include_values": true }))["structuredContent"].clone();
    assert_eq!(value_of(&page), None);
    let refused = act(&mut alone, click(&page, "n3", true));
    assert_eq!(code(&refused), Some("POLICY_DENIED"));
    let shown =
        observe_with(&mut other, json!({ "include_values": true }))["structuredContent"].clone();
    assert_eq!(
        value_of(&shown),
        Some(FIELD_VALUE),
        "the other client's own view"
    );
    assert_eq!(rig.world.events(), 0);
}

#[test]
fn it_14_a_grant_that_leaves_the_application_out_is_refused_at_the_gate() {
    let rig = rig();
    let mut conn = rig.connect(Some(elsewhere()));
    let page = observe(&mut conn);
    let refused = act(&mut conn, click(&page, "e1", true));
    assert_eq!(code(&refused), Some("POLICY_DENIED"), "{refused}");
    assert!(
        !refused_without_lease(&refused),
        "the gate's refusal: {refused}"
    );
    assert_eq!(rig.world.events(), 0);
}

#[test]
fn it_14_two_clients_with_different_read_values_get_their_own_view_of_one_snapshot() {
    let rig = rig();
    let mut shown = rig.connect(Some(full()));
    let mut hidden = rig.connect(Some(blind()));
    let with =
        observe_with(&mut shown, json!({ "include_values": true }))["structuredContent"].clone();
    let without =
        observe_with(&mut hidden, json!({ "include_values": true }))["structuredContent"].clone();
    assert_eq!(with["snapshot_id"], without["snapshot_id"]);
    assert_eq!(value_of(&with), Some(FIELD_VALUE));
    assert_eq!(value_of(&without), None);
    // And the other way round: the client without values holds the lease and publishes.
    shown.release().unwrap();
    assert!(matches!(hidden.acquire(), Ok(Acquired::Granted { .. })));
    let without =
        observe_with(&mut hidden, json!({ "include_values": true }))["structuredContent"].clone();
    let with =
        observe_with(&mut shown, json!({ "include_values": true }))["structuredContent"].clone();
    assert_eq!(with["snapshot_id"], without["snapshot_id"]);
    assert_eq!(value_of(&with), Some(FIELD_VALUE));
    assert_eq!(value_of(&without), None);
}

// ---- 7. a non-holder's dry run ----

#[test]
fn it_15_a_non_holders_dry_run_is_judged_by_the_gate_on_the_current_page_only() {
    let rig = rig();
    let mut a = rig.connect(Some(full()));
    let mut b = rig.connect(Some(full()));
    let first = observe(&mut a);
    let served = observe(&mut b);
    assert_eq!(
        act(&mut b, click(&served, "b1", false))["status"],
        "simulated"
    );

    // Replaced: the holder observes again.
    let second = observe(&mut a);
    let stale = act(&mut b, click(&first, "b2", false));
    assert_eq!(code(&stale), Some("STALE_SNAPSHOT"), "{stale}");
    assert_eq!(
        act(&mut b, click(&second, "b3", false))["status"],
        "simulated"
    );

    // Spent: the holder delivers on it.
    assert!(delivered(&act(&mut a, click(&second, "a1", true))));
    let stale = act(&mut b, click(&second, "b4", false));
    assert_eq!(code(&stale), Some("STALE_SNAPSHOT"), "{stale}");
    assert_eq!(rig.world.events(), 1);
}

// ---- 8. request identifiers per client ----

#[test]
fn it_16_two_clients_with_one_request_id_get_their_own_results_and_each_retry_replays_its_own() {
    let rig = rig();
    let mut a = rig.connect(Some(full()));
    let mut b = rig.connect(Some(full()));
    let page = observe(&mut a);
    let a_first = act_result(&mut a, click(&page, "same", false));
    // Other arguments under the same identifier: b's own request, not a conflict.
    let b_args = target(&page, "input", "same", false);
    let b_first = act_result(&mut b, b_args.clone());
    assert_eq!(b_first["structuredContent"]["status"], "simulated");
    assert_ne!(a_first["structuredContent"], b_first["structuredContent"]);
    assert!(delivered(&act(&mut a, click(&page, "live", true))));

    // The page is spent now, so only a replay can answer "simulated" again.
    let a_retry = act_result(&mut a, click(&page, "same", false));
    let b_retry = act_result(&mut b, b_args);
    assert_eq!(a_retry["structuredContent"], a_first["structuredContent"]);
    assert_eq!(b_retry["structuredContent"], b_first["structuredContent"]);
    let a_live_retry = act(&mut a, click(&page, "live", true));
    assert!(delivered(&a_live_retry), "a replay of the delivered result");
    assert_eq!(rig.world.events(), 1, "the replay delivered nothing new");
}

// ---- a client's own retry is answered before the lease is asked for ----

/// A client that delivered and then lost the lease to another client, which observed again.
struct LostLease {
    rig: Rig,
    a: BrokerConnection,
    b: BrokerConnection,
    /// The arguments of a's delivered request and the whole tool result it got.
    a_request: Value,
    a_first: Value,
    /// b's lease number and its page.
    b_lease: u64,
    b_page: Value,
}

fn delivered_then_lost_the_lease() -> LostLease {
    let rig = rig();
    let mut a = rig.connect(Some(full()));
    let mut b = rig.connect(Some(full()));
    let page = observe(&mut a);
    let a_request = click(&page, "a-live", true);
    let a_first = act_result(&mut a, a_request.clone());
    assert!(delivered(&a_first["structuredContent"]), "{a_first}");
    a.release().unwrap();
    let Ok(Acquired::Granted { number: b_lease }) = b.acquire() else {
        panic!("b is granted the lease");
    };
    let b_page = observe(&mut b);
    assert_eq!(rig.world.events(), 1);
    LostLease {
        rig,
        a,
        b,
        a_request,
        a_first,
        b_lease,
        b_page,
    }
}

/// A tool result without the stage timings of the gate: a replay runs no gate, so it has none,
/// as on the stdio server. Without the lease's `_meta` too: it tells where the client stands
/// now, which is not part of the replayed result.
fn without_action_timings(result: &Value) -> Value {
    let mut result = result.clone();
    if let Some(meta) = result.get_mut("_meta").and_then(Value::as_object_mut) {
        meta.remove(ommatix_adapter_mcp::ACTION_TIMINGS_META_KEY);
        meta.remove(LEASE_META_KEY);
    }
    result
}

#[test]
fn it_16_a_client_that_lost_the_lease_gets_its_own_delivered_result_back_on_a_retry() {
    let mut s = delivered_then_lost_the_lease();
    let retry = act_result(&mut s.a, s.a_request.clone());
    assert_eq!(retry["structuredContent"], s.a_first["structuredContent"]);
    assert_eq!(
        retry["content"], s.a_first["content"],
        "the same text block"
    );
    assert_eq!(
        without_action_timings(&retry),
        without_action_timings(&s.a_first)
    );
    assert_eq!(s.a_first["_meta"][LEASE_META_KEY]["state"], "holder");
    assert_eq!(
        retry["_meta"][LEASE_META_KEY]["state"], "none",
        "the replay comes with where a stands now"
    );
    assert!(
        delivered(&retry["structuredContent"]),
        "it learns it was delivered"
    );
    assert_eq!(s.rig.world.events(), 1, "nothing new is delivered");

    // The other client's lease and page are untouched.
    assert_eq!(s.b.acquire(), Ok(Acquired::Renewed { number: s.b_lease }));
    assert!(delivered(&act(&mut s.b, click(&s.b_page, "b-live", true))));
    assert_eq!(s.rig.world.events(), 2);
}

#[test]
fn it_16_a_retry_with_other_arguments_after_losing_the_lease_is_a_request_conflict() {
    let mut s = delivered_then_lost_the_lease();
    let mut other = target(&s.b_page, "input", "a-live", true);
    other["request_id"] = s.a_request["request_id"].clone();
    let refused = act(&mut s.a, other);
    assert_eq!(code(&refused), Some("REQUEST_CONFLICT"), "{refused}");
    assert!(!delivered(&refused));
    assert_eq!(s.rig.world.events(), 1);
    assert!(delivered(&act(&mut s.b, click(&s.b_page, "b-live", true))));
}

#[test]
fn it_16_a_live_request_new_to_the_clients_journal_still_needs_the_lease() {
    let mut s = delivered_then_lost_the_lease();
    for _ in 0..2 {
        // Refused, so never recorded: the retry is refused again.
        let refused = act(&mut s.a, click(&s.b_page, "a-new", true));
        assert!(refused_without_lease(&refused), "{refused}");
    }
    assert_eq!(s.rig.world.events(), 1);
}

#[test]
fn it_16_a_client_cannot_replay_another_clients_request_id() {
    let s = delivered_then_lost_the_lease();
    let mut c = s.rig.connect(Some(full()));
    let refused = act(&mut c, s.a_request.clone());
    assert!(refused_without_lease(&refused), "{refused}");
    assert_eq!(s.rig.world.events(), 1);
}

#[test]
fn it_16_a_retry_from_a_new_connection_finds_nothing() {
    let s = delivered_then_lost_the_lease();
    let LostLease {
        rig, a, a_request, ..
    } = s;
    a.close();
    let mut again = rig.connect(Some(full()));
    let refused = act(&mut again, a_request);
    assert!(refused_without_lease(&refused), "{refused}");
    assert_eq!(rig.world.events(), 1);
}

// ---- 9. the bound, and leaving frees everything ----

#[test]
fn it_17_a_ninth_client_is_refused_and_a_client_that_left_leaves_nothing_behind() {
    let world = World::new();
    for (bound, term) in [(9, TERM), (0, TERM), (1, Duration::ZERO)] {
        let error = Broker::new(
            EngineConfig::new(SESSION),
            world.ports(),
            McpConfig::default(),
            term,
            bound,
        )
        .err();
        let expected = if term.is_zero() {
            BrokerError::ZeroTerm
        } else {
            BrokerError::ClientBound
        };
        assert_eq!(error, Some(expected), "bound {bound}, term {term:?}");
    }

    let rig = rig();
    let mut first = rig.connect(Some(full()));
    let mut leaving = rig.connect(Some(reader()));
    let third = rig.connect(Some(full()));
    let mut others: Vec<BrokerConnection> = (3..8).map(|_| rig.connect(Some(full()))).collect();
    assert_eq!(
        rig.broker.connect(Some(full())).err(),
        Some(BrokerError::Lease(LeaseRefusal::TooManyClients))
    );

    assert_eq!(leaving.acquire(), Ok(Acquired::Queued { position: 1 }));
    assert_eq!(third.acquire(), Ok(Acquired::Queued { position: 2 }));
    observe(&mut first);
    let served = observe(&mut leaving);
    let _ = act(&mut leaving, click(&served, "l1", false));
    let _ = act(&mut leaving, click(&served, "l2", false));
    let before = rig.broker.retained().unwrap();
    let leaving_id = leaving.client();
    assert!(before.clients.contains(&leaving_id));
    leaving.close();

    let after = rig.broker.retained().unwrap();
    assert!(!after.clients.contains(&leaving_id), "its grant is gone");
    assert_eq!(after.clients.len(), 7);
    assert!(!after.grant_installed, "no grant stays installed");
    assert_eq!(
        after.engine["journal_entries"],
        before.engine["journal_entries"] - 2,
        "its journal is gone"
    );
    // Its place in the queue is gone: the lease passes to the client behind it.
    first.release().unwrap();
    assert!(matches!(third.acquire(), Ok(Acquired::Renewed { .. })));
    // Its place among the clients is free again.
    let newcomer = rig.connect(Some(full()));
    assert_eq!(newcomer.acquire(), Ok(Acquired::Queued { position: 1 }));
    others.clear();
    assert_eq!(rig.broker.retained().unwrap().clients.len(), 3);
}

// ---- 10. the last client purges, the others do not ----

#[test]
fn it_18_only_the_last_client_to_leave_purges_the_engine() {
    let rig = rig();
    let mut a = rig.connect(Some(full()));
    let mut b = rig.connect(Some(full()));
    let mut c = rig.connect(Some(reader()));
    let page = observe(&mut a);
    let b_dry = act(&mut b, click(&page, "r1", false));
    let _ = act(&mut c, click(&page, "r1", false));
    let entries = rig.engine_sizes()["journal_entries"];

    c.close();
    let sizes = rig.engine_sizes();
    assert_eq!(sizes["snapshots"], 1, "no purge while others remain");
    assert_eq!(sizes["journal_entries"], entries - 1);
    assert!(!rig.broker.retained().unwrap().grant_installed);
    let served = observe(&mut b);
    assert_eq!(
        served["snapshot_id"], page["snapshot_id"],
        "the published page"
    );
    assert_eq!(
        act(&mut b, click(&page, "r1", false)),
        b_dry,
        "its own journal"
    );
    assert_eq!(
        act(&mut b, click(&page, "r2", false))["status"],
        "simulated"
    );

    a.close();
    assert_eq!(rig.engine_sizes()["snapshots"], 1, "b remains");
    b.close();
    let sizes = rig.engine_sizes();
    for key in ["snapshots", "base_frames", "journal_entries", "live_tracks"] {
        assert_eq!(sizes[key], 0, "{key} after the last client left");
    }
    assert!(rig.broker.retained().unwrap().clients.is_empty());
}

// ---- 11. one client is the stdio server ----

/// The stdio server and a broker with one client, fed the same messages in lockstep.
struct Twin {
    _stdio_world: World,
    _broker_world: World,
    stdio: Connection,
    broker: BrokerConnection,
    next_id: u64,
    modern: bool,
    compared: usize,
}

impl Twin {
    fn new(config: McpConfig, modern: bool) -> Self {
        let policy = live_policy();
        let equal_to_policy = Grant {
            applications: policy.allowed_applications.iter().cloned().collect(),
            deliver_input: policy.actuation_enabled,
            read_values: policy.include_values,
            ..Grant::default()
        };
        Self::with_grant(config, modern, equal_to_policy)
    }

    /// The stdio server and a broker whose sole client holds `grant`.
    fn with_grant(config: McpConfig, modern: bool, grant: Grant) -> Self {
        let stdio_world = World::new();
        let broker_world = World::new();
        let stdio = stdio_world.server(config).connect();
        let broker = broker_world.broker(config, 8).connect(Some(grant)).unwrap();
        Self {
            _stdio_world: stdio_world,
            _broker_world: broker_world,
            stdio,
            broker,
            next_id: 0,
            modern,
            compared: 0,
        }
    }

    /// Sends one raw message to both; the two response lines must be identical.
    fn raw(&mut self, message: &str) -> Option<Value> {
        let stdio = self.stdio.handle_message(message.as_bytes());
        let broker = self.broker.connection().handle_message(message.as_bytes());
        assert_eq!(stdio, broker, "the broker answered {message} differently");
        self.compared += 1;
        stdio.map(|line| serde_json::from_str(&line).unwrap())
    }

    fn request(&mut self, method: &str, mut params: Value) -> Value {
        self.next_id += 1;
        if self.modern {
            params["_meta"] = modern_meta();
        }
        let message = json!({ "jsonrpc": "2.0", "id": self.next_id, "method": method,
                              "params": params });
        self.raw(&message.to_string()).expect("a response")
    }

    #[allow(clippy::needless_pass_by_value)] // call sites build the arguments inline
    fn tool(&mut self, name: &str, arguments: Value) -> Value {
        self.request(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        )
    }

    fn structured(&mut self, name: &str, arguments: Value) -> Value {
        self.tool(name, arguments)["result"]["structuredContent"].clone()
    }
}

fn scripted_session(twin: &mut Twin) {
    twin.request("tools/list", json!({}));
    let first = twin.structured("observe_screen", json!({ "limit": 2 }));
    assert_eq!(first["truncated"], true);
    let next = twin.structured(
        "observe_screen",
        json!({ "limit": 2, "cursor": first["next_cursor"] }),
    );
    assert_eq!(next["snapshot_id"], first["snapshot_id"]);
    twin.structured("observe_screen", json!({ "query": BUTTON }));
    let page = twin.structured("observe_screen", json!({ "include_values": true }));
    assert_eq!(value_of(&page), Some(FIELD_VALUE));
    assert_eq!(
        twin.structured("execute_action", click(&page, "dry", false))["status"],
        "simulated"
    );
    twin.structured("execute_action", click(&page, "dry", false));
    let conflict = twin.structured("execute_action", target(&page, "input", "dry", false));
    assert_eq!(code(&conflict), Some("REQUEST_CONFLICT"));
    assert!(delivered(
        &twin.structured("execute_action", click(&page, "live", true))
    ));
    assert!(delivered(
        &twin.structured("execute_action", click(&page, "live", true))
    ));
    let stale = twin.structured("execute_action", click(&page, "again", true));
    assert_eq!(code(&stale), Some("STALE_SNAPSHOT"));
    let page = twin.structured("observe_screen", json!({}));
    let mut elsewhere = click(&page, "bad-target", true);
    elsewhere["target_id"] = json!("e999");
    assert_eq!(
        code(&twin.structured("execute_action", elsewhere)),
        Some("TARGET_NOT_FOUND")
    );
    assert!(delivered(
        &twin.structured("execute_action", click(&page, "live-2", true))
    ));
    twin.tool("execute_action", json!({ "x": 1, "y": 2 }));
    twin.tool("no_such_tool", json!({}));
    twin.request("no/such/method", json!({}));
    let metrics = twin.structured("get_engine_metrics", json!({}));
    assert_eq!(metrics["delivered_actions"], 2);
    twin.raw("not json");
    twin.raw(r#"{"jsonrpc":"2.0","method":"notifications/cancelled"}"#);
}

#[test]
fn it_19_one_client_whose_grant_equals_the_policy_gets_the_stdio_servers_responses_byte_for_byte() {
    // The modern profile.
    let mut twin = Twin::new(McpConfig::default(), true);
    twin.request("server/discover", json!({}));
    scripted_session(&mut twin);
    assert!(twin.compared >= 20);

    // The legacy profile, with its handshake.
    let mut twin = Twin::new(McpConfig::with_legacy(), false);
    twin.raw(r#"{"jsonrpc":"2.0","id":0,"method":"ping"}"#);
    twin.request(
        "initialize",
        json!({ "protocolVersion": "2025-11-25", "capabilities": {},
                "clientInfo": { "name": "broker-tests", "version": "1.0" } }),
    );
    twin.raw(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
    twin.request("ping", json!({}));
    scripted_session(&mut twin);
    assert!(twin.compared >= 20);
}

// ---- 12. message bounds on a broker connection ----

/// A modern `tools/list` request padded with spaces to exactly `len` bytes.
fn padded_request(id: u64, len: usize) -> String {
    let base = json!({ "jsonrpc": "2.0", "id": id, "method": "tools/list",
                       "params": { "_meta": modern_meta() } })
    .to_string();
    let mut padded = base[..base.len() - 1].to_owned();
    padded.push_str(&" ".repeat(len - base.len()));
    padded.push('}');
    padded
}

fn served_lines(output: Vec<u8>) -> Vec<String> {
    let output = String::from_utf8(output).expect("UTF-8 output");
    assert!(output.is_empty() || output.ends_with('\n'));
    output.lines().map(str::to_owned).collect()
}

#[test]
fn it_19_oversized_and_malformed_messages_keep_the_stdio_servers_bounds_and_codes() {
    let observe = json!({ "jsonrpc": "2.0", "id": 9, "method": "tools/call",
                          "params": { "_meta": modern_meta(), "name": "observe_screen",
                                      "arguments": {} } })
    .to_string();
    let mut input = Vec::new();
    for line in [
        padded_request(1, DEFAULT_MAX_MESSAGE_BYTES),
        padded_request(2, DEFAULT_MAX_MESSAGE_BYTES + 1),
        "x".repeat(4 * 1024 * 1024),
        "not json".to_owned(),
        "[1, 2]".to_owned(),
        r#"{"jsonrpc":"1.0","id":3,"method":"tools/list"}"#.to_owned(),
        r#"{"jsonrpc":"2.0","id":{"a":1},"method":"tools/list"}"#.to_owned(),
        "   ".to_owned(),
        format!("\u{feff}{}", padded_request(4, 300)),
        observe,
        padded_request(5, 300),
    ] {
        input.extend_from_slice(line.as_bytes());
        input.push(b'\n');
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let stdio_world = World::new();
    let mut stdio = Vec::new();
    runtime
        .block_on(
            stdio_world
                .server(McpConfig::default())
                .serve(input.as_slice(), &mut stdio),
        )
        .unwrap();
    let world = World::new();
    let broker = world.broker(McpConfig::default(), 8);
    let conn = broker.connect(Some(full())).unwrap();
    let mut output = Vec::new();
    runtime
        .block_on(conn.serve(input.as_slice(), &mut output))
        .unwrap();

    let lines = served_lines(output);
    assert_eq!(lines, served_lines(stdio));
    assert_eq!(lines.len(), 10, "{lines:?}");
    let responses: Vec<Value> = lines
        .iter()
        .map(|l| {
            assert!(l.len() <= DEFAULT_MAX_MESSAGE_BYTES);
            serde_json::from_str(l).unwrap()
        })
        .collect();
    assert_eq!(responses[0]["id"], 1, "exactly the limit is accepted");
    for oversized in &responses[1..3] {
        assert_eq!(error_code(oversized), -32600);
        assert_eq!(oversized["id"], Value::Null);
        assert_eq!(
            oversized["error"]["data"]["maxMessageBytes"],
            DEFAULT_MAX_MESSAGE_BYTES
        );
    }
    assert_eq!(error_code(&responses[3]), -32700);
    for invalid in &responses[4..7] {
        assert_eq!(error_code(invalid), -32600, "{invalid}");
    }
    assert_eq!(responses[7]["id"], 4, "a byte-order mark is skipped");
    assert_eq!(responses[8]["result"]["isError"], false);
    assert_eq!(responses[9]["id"], 5, "the stream recovers");
    // The connection ended, and it was the only one: the engine is purged.
    assert_eq!(broker.retained().unwrap().engine["snapshots"], 0);
}

// ---- the lock poisoned by a panic fails closed ----

#[test]
fn it_20_a_call_that_panics_under_the_lock_leaves_the_broker_closed_to_every_request() {
    let rig = rig();
    let mut a = rig.connect(Some(full()));
    let page = observe(&mut a);
    rig.world.fail.store(true, Ordering::SeqCst);
    let message = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                          "params": { "_meta": modern_meta(), "name": "execute_action",
                                      "arguments": click(&page, "boom", true) } })
    .to_string();
    let panicked = catch_unwind(AssertUnwindSafe(|| {
        a.connection().handle_message(message.as_bytes())
    }));
    assert!(panicked.is_err(), "the actuator panicked");
    rig.world.fail.store(false, Ordering::SeqCst);

    let page_again = call(a.connection(), 2, "observe_screen", json!({}));
    assert_eq!(error_code(&page_again), -32603, "{page_again}");
    let live = call(
        a.connection(),
        3,
        "execute_action",
        click(&page, "after", true),
    );
    assert_eq!(error_code(&live), -32603, "{live}");
    let tools = common::modern(a.connection(), 4, "tools/list", json!({}));
    assert!(
        tools["result"]["tools"].is_array(),
        "the protocol still answers"
    );
    assert_eq!(a.acquire(), Err(BrokerError::Unavailable));
    assert_eq!(a.release(), Err(BrokerError::Unavailable));
    assert_eq!(
        rig.broker.connect(Some(full())).err(),
        Some(BrokerError::Unavailable)
    );
    assert!(rig.broker.retained().is_none());
    assert_eq!(rig.world.events(), 0, "nothing was delivered");
    a.close();
}

// ---- 13. generated interleavings, one thread ----

/// Fixed-seed generator (splitmix64): the same sequence on every run, with no random crate.
struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A number in `0..n`, for `n > 0`.
    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next_u64() % u64::try_from(n).unwrap()).unwrap()
    }

    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Full,
    Reader,
    Blind,
    Elsewhere,
    Without,
}

impl Kind {
    const ALL: [Kind; 5] = [
        Kind::Full,
        Kind::Reader,
        Kind::Blind,
        Kind::Elsewhere,
        Kind::Without,
    ];

    fn grant(self) -> Option<Grant> {
        match self {
            Kind::Full => Some(full()),
            Kind::Reader => Some(reader()),
            Kind::Blind => Some(blind()),
            Kind::Elsewhere => Some(elsewhere()),
            Kind::Without => None,
        }
    }

    /// Whether the gate lets this client deliver.
    fn delivers(self) -> bool {
        matches!(self, Kind::Full | Kind::Blind)
    }

    fn reads_values(self) -> bool {
        matches!(self, Kind::Full | Kind::Reader | Kind::Elsewhere)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Seen {
    Connected,
    ConnectRefused,
    Left,
    LastLeft,
    Granted,
    Queued,
    Renewed,
    Implicit,
    RenewalRefused,
    Released,
    LeftQueue,
    ReleaseRefused,
    Published,
    Served,
    NothingPublished,
    ValuesShown,
    ValuesHidden,
    Simulated,
    DryStale,
    Delivered,
    NoLease,
    GateDenied,
    LiveStale,
    Replayed,
    ReplayedWithoutLease,
    Stopped,
    Resumed,
    Purged,
    TimeMoved,
    LeaseSpent,
    Metrics,
}

const EVERY_OUTCOME: [Seen; 31] = [
    Seen::Connected,
    Seen::ConnectRefused,
    Seen::Left,
    Seen::LastLeft,
    Seen::Granted,
    Seen::Queued,
    Seen::Renewed,
    Seen::Implicit,
    Seen::RenewalRefused,
    Seen::Released,
    Seen::LeftQueue,
    Seen::ReleaseRefused,
    Seen::Published,
    Seen::Served,
    Seen::NothingPublished,
    Seen::ValuesShown,
    Seen::ValuesHidden,
    Seen::Simulated,
    Seen::DryStale,
    Seen::Delivered,
    Seen::NoLease,
    Seen::GateDenied,
    Seen::LiveStale,
    Seen::Replayed,
    Seen::ReplayedWithoutLease,
    Seen::Stopped,
    Seen::Resumed,
    Seen::Purged,
    Seen::TimeMoved,
    Seen::LeaseSpent,
    Seen::Metrics,
];

/// The published snapshot as the sequential run sees it.
#[derive(Debug, Clone)]
struct Snap {
    id: String,
    captured: Duration,
    spent: bool,
}

/// The sequential run: the lease table driven at the instants and in the order the broker is
/// specified to drive it, and the engine's state as far as a delivery depends on it.
struct Model {
    leases: LeaseTable,
    connected: BTreeSet<ClientId>,
    stopped: bool,
    purge: bool,
    current: Option<Snap>,
    /// Per client, the results the engine journaled, by request identifier.
    journals: BTreeMap<ClientId, BTreeMap<String, Value>>,
    /// How many times each kind of outcome occurred.
    seen: BTreeMap<Seen, usize>,
}

impl Model {
    fn new(max_clients: usize) -> Self {
        Self {
            leases: LeaseTable::new(max_clients.try_into().unwrap(), TERM).unwrap(),
            connected: BTreeSet::new(),
            stopped: false,
            purge: false,
            current: None,
            journals: BTreeMap::new(),
            seen: BTreeMap::new(),
        }
    }

    fn saw(&mut self, outcome: Seen) {
        *self.seen.entry(outcome).or_default() += 1;
    }

    fn purge_engine(&mut self) {
        self.current = None;
        self.journals.clear();
    }

    fn enter(&mut self) {
        let purged = std::mem::take(&mut self.purge);
        if purged {
            self.purge_engine();
            self.saw(Seen::Purged);
        }
        if purged || self.stopped {
            let change = self.leases.revoke();
            self.apply(&change);
        }
    }

    fn apply(&mut self, change: &LeaseChange) {
        if change.spend_snapshot {
            if let Some(snap) = self.current.as_mut() {
                snap.spent = true;
            }
            self.saw(Seen::LeaseSpent);
        }
    }

    /// A tool call: the request boundary, then the call's own entry and settlement.
    fn tool(&mut self, client: ClientId, now: Duration, observe: bool) -> bool {
        self.enter();
        self.enter();
        let outcome = if observe {
            self.leases.publishes(client, now)
        } else {
            self.leases.may_deliver(client, now)
        };
        self.apply(&outcome.change);
        outcome.result.unwrap()
    }

    /// Whether the gate passes an action that cites `snapshot` at `now`.
    fn current_and_fresh(&self, snapshot: &Value, now: Duration) -> bool {
        self.current.as_ref().is_some_and(|snap| {
            snapshot == snap.id.as_str()
                && !snap.spent
                && now.saturating_sub(snap.captured) <= MAX_AGE
        })
    }

    /// The clients that may deliver at `now`, asked on a copy, so that nothing settles.
    fn holders(&self, now: Duration) -> Vec<ClientId> {
        let mut copy = self.leases.clone();
        self.connected
            .iter()
            .copied()
            .filter(|client| copy.may_deliver(*client, now).result == Ok(true))
            .collect()
    }
}

struct Slot {
    conn: BrokerConnection,
    kind: Kind,
    page: Option<Value>,
    last: Option<Value>,
    /// The ticket the client attached with, when it did ([`Drive::Tickets`]).
    ticket: Option<String>,
}

/// Every action response must be free of screen text.
fn assert_no_screen_text(response: &Value) {
    let text = response.to_string();
    for word in SCREEN_TEXT {
        assert!(!text.contains(word), "{word} in {text}");
    }
}

/// How the clients of a generated run ask for the lease.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Drive {
    /// Through [`BrokerConnection::acquire`] and [`BrokerConnection::release`].
    Methods,
    /// Only through the `lease` argument of `observe_screen` (ADR-0039, decision 5), with every
    /// `io.ommatix/lease` `_meta` compared with the sequential run's prediction.
    Wire,
    /// Through the methods, with about half the clients admitted by a ticket whose grant the
    /// operator's store changes between calls (ADR-0040, decision 5): the kind of a ticket's
    /// client is the grant the store lists at that call.
    Tickets,
}

/// The `io.ommatix/lease` `_meta` a response must carry, built here from the sequential run's
/// table, independently of the broker's serializer.
fn predicted_lease(standing: Standing, shared_age: Option<Duration>) -> Value {
    let (state, number, position) = match standing {
        Standing::Holder { number } => ("holder", json!(number), Value::Null),
        Standing::Waiting { position } => ("waiting", Value::Null, json!(position)),
        Standing::None => ("none", Value::Null, Value::Null),
    };
    json!({
        "state": state,
        "number": number,
        "position": position,
        "shared": shared_age.is_some(),
        "age_ms": shared_age.map(|age| u64::try_from(age.as_millis()).unwrap()),
    })
}

/// Checks a response's `io.ommatix/lease` against the sequential run: present exactly when the
/// request carried `lease` or more than one client is connected (ADR-0039, decision 5).
fn check_lease_meta(
    model: &Model,
    client: ClientId,
    result: &Value,
    asked: bool,
    shared_age: Option<Duration>,
    step: usize,
) {
    let meta = result
        .get("_meta")
        .and_then(|meta| meta.get(LEASE_META_KEY));
    if asked || model.connected.len() > 1 {
        let expected = predicted_lease(model.leases.standing(client), shared_age);
        assert_eq!(meta, Some(&expected), "step {step}: {result}");
    } else {
        assert_eq!(
            meta, None,
            "step {step}: a sole client that did not ask: {result}"
        );
    }
}

/// What an observation answered, checked against the sequential run, which it updates: a new
/// snapshot for a client that publishes, the published page served again otherwise, or
/// `STALE_SNAPSHOT` with nothing published. Returns the served page's age when it was served.
fn observed(
    model: &mut Model,
    slot: &mut Slot,
    result: &Value,
    publishes: bool,
    values: bool,
    now: Duration,
    step: usize,
) -> Option<Duration> {
    let page = result["structuredContent"].clone();
    let mut shared_age = None;
    if publishes {
        let snapshot = page["snapshot_id"].as_str().expect("a page").to_owned();
        if let Some(previous) = &model.current {
            assert_ne!(previous.id, snapshot, "step {step}: a new snapshot");
        }
        model.current = Some(Snap {
            id: snapshot,
            captured: now,
            spent: false,
        });
        model.saw(Seen::Published);
    } else if let Some(snap) = &model.current {
        assert_eq!(page["snapshot_id"], snap.id.as_str(), "step {step}: served");
        shared_age = Some(now.saturating_sub(snap.captured));
        model.saw(Seen::Served);
    } else {
        assert_eq!(code(&page), Some("STALE_SNAPSHOT"), "step {step}: {page}");
        model.saw(Seen::NothingPublished);
    }
    if page["elements"].is_array() {
        let shown = value_of(&page).is_some();
        assert_eq!(shown, values && slot.kind.reads_values(), "step {step}");
        model.saw(if shown {
            Seen::ValuesShown
        } else {
            Seen::ValuesHidden
        });
        slot.page = Some(page);
    }
    shared_age
}

#[test]
fn it_21_generated_interleavings_deliver_once_per_snapshot_only_from_the_holder_under_its_grant() {
    generated_run(Drive::Methods);
}

#[test]
fn it_21_generated_interleavings_that_ask_for_the_lease_only_on_the_wire_keep_every_invariant() {
    generated_run(Drive::Wire);
}

#[test]
fn it_23_generated_interleavings_with_clients_admitted_by_ticket_and_grants_changed_between_calls_keep_every_invariant()
 {
    generated_run(Drive::Tickets);
}

#[allow(clippy::too_many_lines)] // one generated run: each kind of step beside its model
fn generated_run(drive: Drive) {
    const STEPS: usize = 5_000;
    const SLOTS: usize = 5;
    const MAX_CLIENTS: usize = 4;
    let world = World::new();
    let grants = Arc::new(Grants::default());
    let broker = match drive {
        Drive::Tickets => world.ticket_broker(grants.clone(), MAX_CLIENTS),
        Drive::Methods | Drive::Wire => world.broker(McpConfig::default(), MAX_CLIENTS),
    };
    let mut model = Model::new(MAX_CLIENTS);
    let mut rng = Rng(match drive {
        Drive::Methods => 0x0B40_4E55,
        Drive::Wire => 0x5EED_0006,
        Drive::Tickets => 0x71C4_E709,
    });
    // Tickets issued, grants changed in the store, and tool calls by clients with a ticket.
    let (mut issued, mut changes, mut ticket_calls) = (0_u64, 0_usize, 0_usize);
    // Places held for connections whose handshake is not read yet, and what happened to them:
    // taken, refused at the bound, given to an admitted client.
    let mut reservations: Vec<Reservation> = Vec::new();
    let (mut reserved, mut reserve_refused, mut reserved_admitted) = (0_usize, 0_usize, 0_usize);
    let mut slots: Vec<Option<Slot>> = (0..SLOTS).map(|_| None).collect();
    let mut next_request = 0_u64;
    // The witness: every delivery, in the order the broker's lock was taken (one thread).
    let mut witness: Vec<(usize, ClientId, String)> = Vec::new();
    let mut per_snapshot: BTreeMap<String, usize> = BTreeMap::new();

    for step in 0..STEPS {
        // The operator changes the grant of a client with a ticket, between two calls.
        if drive == Drive::Tickets && rng.chance(8) {
            let ticketed: Vec<usize> = (0..SLOTS)
                .filter(|i| slots[*i].as_ref().is_some_and(|s| s.ticket.is_some()))
                .collect();
            if !ticketed.is_empty() {
                let slot = slots[ticketed[rng.below(ticketed.len())]].as_mut().unwrap();
                let kind = Kind::ALL[rng.below(Kind::ALL.len())];
                grants.set(slot.ticket.as_deref().unwrap(), kind.grant());
                slot.kind = kind;
                changes += 1;
            }
        }
        // A listener takes a place for a connection it accepted, or one is dropped unused.
        if drive == Drive::Tickets && rng.chance(4) {
            if !reservations.is_empty() && rng.chance(60) {
                reservations.swap_remove(rng.below(reservations.len()));
            } else {
                let room = model.connected.len() + reservations.len() < MAX_CLIENTS;
                match broker.reserve() {
                    Ok(reservation) => {
                        assert!(room, "step {step}: a place beyond the bound");
                        reservations.push(reservation);
                        reserved += 1;
                    }
                    Err(error) => {
                        assert!(!room, "step {step}: refused with room: {error:?}");
                        assert_eq!(error, BrokerError::Lease(LeaseRefusal::TooManyClients));
                        reserve_refused += 1;
                    }
                }
            }
        }
        let now = world.clock.now();
        // Half the steps go to the holder, if any, so that deliveries are frequent.
        let holder = model.holders(now).first().copied();
        let index = slots
            .iter()
            .position(|slot| slot.as_ref().map(|s| s.conn.client()) == holder)
            .filter(|_| holder.is_some() && rng.chance(50))
            .unwrap_or_else(|| rng.below(SLOTS));
        let dice = rng.below(100);
        match (dice, slots[index].is_some()) {
            (0..=9, false) => {
                let kind = Kind::ALL[rng.below(Kind::ALL.len())];
                let ticket = (drive == Drive::Tickets && rng.chance(50)).then(|| {
                    issued += 1;
                    let ticket = ticket(issued);
                    grants.set(&ticket, kind.grant());
                    ticket
                });
                // A ticket's connection admitted in a place reserved for it, half the time.
                let reservation = (ticket.is_some() && !reservations.is_empty() && rng.chance(50))
                    .then(|| reservations.pop())
                    .flatten();
                model.enter();
                // Without a place of its own, a connection finds the bound filled by clients and
                // the others' reservations; the lease table alone would let it in.
                let crowded = reservation.is_none()
                    && !reservations.is_empty()
                    && model.connected.len() + reservations.len() >= MAX_CLIENTS;
                let expected = if crowded {
                    Err(LeaseRefusal::TooManyClients)
                } else {
                    let expected = model.leases.connect(now);
                    model.apply(&expected.change);
                    expected.result
                };
                reserved_admitted += usize::from(reservation.is_some());
                let actual = match (&ticket, reservation) {
                    (Some(ticket), Some(reservation)) => {
                        reservation.admit(ticket.clone().into_bytes())
                    }
                    (Some(ticket), None) => broker.admit(ticket.clone().into_bytes()),
                    (None, _) => broker.connect(kind.grant()),
                };
                match (expected, actual) {
                    (Ok(id), Ok(conn)) => {
                        assert_eq!(conn.client(), id);
                        model.connected.insert(id);
                        slots[index] = Some(Slot {
                            conn,
                            kind,
                            page: None,
                            last: None,
                            ticket,
                        });
                        model.saw(Seen::Connected);
                    }
                    (Err(LeaseRefusal::TooManyClients), Err(error)) => {
                        assert_eq!(error, BrokerError::Lease(LeaseRefusal::TooManyClients));
                        model.saw(Seen::ConnectRefused);
                    }
                    (expected, actual) => {
                        panic!("step {step}: expected {expected:?}, got {:?}", actual.err())
                    }
                }
            }
            (0..=9, true) => {
                let slot = slots[index].take().unwrap();
                let id = slot.conn.client();
                slot.conn.close();
                let change = model.leases.disconnect(id, now);
                assert_eq!(change.result, Ok(()));
                model.apply(&change.change);
                model.connected.remove(&id);
                model.journals.remove(&id);
                if model.connected.is_empty() {
                    model.purge_engine();
                    model.saw(Seen::LastLeft);
                } else {
                    model.saw(Seen::Left);
                }
            }
            (_, false) => {}
            (10..=19, true) if drive != Drive::Wire => {
                let slot = slots[index].as_ref().unwrap();
                let id = slot.conn.client();
                model.enter();
                let expected = model.leases.acquire(id, now);
                model.apply(&expected.change);
                let actual = slot.conn.acquire();
                assert_eq!(
                    actual,
                    expected.result.map_err(BrokerError::Lease),
                    "step {step}"
                );
                model.saw(match actual {
                    Ok(Acquired::Granted { .. }) => Seen::Granted,
                    Ok(Acquired::Queued { .. }) => Seen::Queued,
                    Ok(Acquired::Renewed { .. }) => Seen::Renewed,
                    Ok(Acquired::Implicit) => Seen::Implicit,
                    Err(_) => Seen::RenewalRefused,
                });
            }
            (20..=25, true) if drive != Drive::Wire => {
                let slot = slots[index].as_ref().unwrap();
                let id = slot.conn.client();
                model.enter();
                let expected = model.leases.release(id, now);
                model.apply(&expected.change);
                let actual = slot.conn.release();
                assert_eq!(
                    actual,
                    expected.result.map_err(BrokerError::Lease),
                    "step {step}"
                );
                model.saw(match actual {
                    Ok(Released::LeftQueue) => Seen::LeftQueue,
                    Ok(_) => Seen::Released,
                    Err(_) => Seen::ReleaseRefused,
                });
            }
            (26..=35, true) => {
                let millis = 100 + rng.below(1_400);
                world.advance(Duration::from_millis(u64::try_from(millis).unwrap()));
                model.saw(Seen::TimeMoved);
            }
            // The lease asked for on the wire: the request boundary, the call's entry, the
            // lease operation at the call's instant, then the settlement and the observation.
            (10..=25, true) => {
                let acquire = dice <= 19;
                let slot = slots[index].as_mut().unwrap();
                let id = slot.conn.client();
                let values = rng.chance(50);
                model.enter();
                model.enter();
                let mut left_queue = false;
                let answer = if acquire {
                    let expected = model.leases.acquire(id, now);
                    model.apply(&expected.change);
                    expected.result.map(Some)
                } else {
                    let expected = model.leases.release(id, now);
                    model.apply(&expected.change);
                    left_queue = expected.result == Ok(Released::LeftQueue);
                    expected.result.map(|_| None)
                };
                let settled = model.leases.publishes(id, now);
                model.apply(&settled.change);
                let publishes = settled.result.unwrap();
                let lease = if acquire { "acquire" } else { "release" };
                let result = observe_with(
                    &mut slot.conn,
                    json!({ "include_values": values, "lease": lease }),
                );
                let shared_age = observed(&mut model, slot, &result, publishes, values, now, step);
                check_lease_meta(&model, id, &result, true, shared_age, step);
                // The table's own answer, told independently of `standing`.
                let state = &result["_meta"][LEASE_META_KEY];
                model.saw(match answer {
                    Ok(Some(Acquired::Granted { number })) => {
                        assert_eq!(state["number"], number, "step {step}");
                        Seen::Granted
                    }
                    Ok(Some(Acquired::Renewed { number })) => {
                        assert_eq!(state["number"], number, "step {step}");
                        Seen::Renewed
                    }
                    Ok(Some(Acquired::Queued { position })) => {
                        assert_eq!(state["position"], position, "step {step}");
                        Seen::Queued
                    }
                    Ok(Some(Acquired::Implicit)) => {
                        assert_eq!(state["state"], "holder", "step {step}");
                        Seen::Implicit
                    }
                    Ok(None) if left_queue => Seen::LeftQueue,
                    Ok(None) => Seen::Released,
                    Err(_) if acquire => Seen::RenewalRefused,
                    Err(_) => Seen::ReleaseRefused,
                });
            }
            (36..=52, true) => {
                let slot = slots[index].as_mut().unwrap();
                let id = slot.conn.client();
                let values = rng.chance(50);
                let publishes = model.tool(id, now, true);
                ticket_calls += usize::from(slot.ticket.is_some());
                let result = observe_with(&mut slot.conn, json!({ "include_values": values }));
                let shared_age = observed(&mut model, slot, &result, publishes, values, now, step);
                if drive == Drive::Wire {
                    check_lease_meta(&model, id, &result, false, shared_age, step);
                }
            }
            (53..=86, true) => {
                let live = dice >= 63;
                let retry = dice >= 80;
                let slot = slots[index].as_mut().unwrap();
                let id = slot.conn.client();
                let arguments = if retry {
                    match &slot.last {
                        Some(last) => last.clone(),
                        None => continue,
                    }
                } else {
                    let Some(page) = &slot.page else { continue };
                    next_request += 1;
                    let request_id = format!("r{next_request}");
                    let role = if rng.chance(50) { "button" } else { "input" };
                    target(page, role, &request_id, live)
                };
                let live = arguments["dry_run"] == false;
                let request_id = arguments["request_id"].as_str().unwrap().to_owned();
                let holds = model.tool(id, now, false);
                ticket_calls += usize::from(slot.ticket.is_some());
                let whole = act_result(&mut slot.conn, arguments.clone());
                if drive == Drive::Wire {
                    check_lease_meta(&model, id, &whole, false, None, step);
                }
                let response = whole["structuredContent"].clone();
                assert_no_screen_text(&response);
                slot.last = Some(arguments.clone());
                // A client's own retry reaches the engine whoever holds the lease (ADR-0039,
                // decision 11); anything else live needs the lease.
                let replay = model
                    .journals
                    .get(&id)
                    .and_then(|journal| journal.get(&request_id))
                    .cloned();
                let reaches_engine = !live || holds || replay.is_some();
                let outcome = if let Some(stored) = replay {
                    assert_eq!(
                        response, stored,
                        "step {step}: a retry replays its own result"
                    );
                    if live && !holds {
                        Seen::ReplayedWithoutLease
                    } else {
                        Seen::Replayed
                    }
                } else if !reaches_engine {
                    assert!(refused_without_lease(&response), "step {step}: {response}");
                    Seen::NoLease
                } else {
                    let fresh = model.current_and_fresh(&arguments["snapshot_id"], now);
                    let outcome = match (live, fresh) {
                        (_, false) => {
                            assert_eq!(code(&response), Some("STALE_SNAPSHOT"), "step {step}");
                            if live {
                                Seen::LiveStale
                            } else {
                                Seen::DryStale
                            }
                        }
                        (false, true) => {
                            assert_eq!(response["status"], "simulated", "step {step}");
                            Seen::Simulated
                        }
                        (true, true) if model.stopped || !slot.kind.delivers() => {
                            assert_eq!(code(&response), Some("POLICY_DENIED"), "step {step}");
                            assert!(!refused_without_lease(&response));
                            Seen::GateDenied
                        }
                        (true, true) => {
                            assert!(delivered(&response), "step {step}: {response}");
                            model.current.as_mut().unwrap().spent = true;
                            Seen::Delivered
                        }
                    };
                    model
                        .journals
                        .entry(id)
                        .or_default()
                        .insert(request_id, response.clone());
                    outcome
                };
                let replayed = matches!(outcome, Seen::Replayed | Seen::ReplayedWithoutLease);
                if delivered(&response) && !replayed {
                    assert!(
                        slot.kind.delivers(),
                        "step {step}: a {:?} client",
                        slot.kind
                    );
                    let snapshot = response["snapshot_id"].as_str().unwrap().to_owned();
                    *per_snapshot.entry(snapshot.clone()).or_default() += 1;
                    witness.push((step, id, snapshot));
                }
                model.saw(outcome);
            }
            // The stop: engaged on a quarter of these steps, released on all.
            (87..=90, true) if model.stopped || rng.chance(25) => {
                let stopped = !model.stopped;
                world.operator.set_stopped(stopped);
                model.stopped = stopped;
                model.saw(if stopped {
                    Seen::Stopped
                } else {
                    Seen::Resumed
                });
            }
            (91..=92, true) => {
                world.operator.request_purge();
                model.purge = true;
            }
            (_, true) => {
                let slot = slots[index].as_mut().unwrap();
                let id = slot.conn.client();
                model.tool(id, now, false);
                ticket_calls += usize::from(slot.ticket.is_some());
                let result = call_ok(slot.conn.connection(), 1, "get_engine_metrics", json!({}));
                if drive == Drive::Wire {
                    assert!(result["_meta"].get(LEASE_META_KEY).is_none(), "step {step}");
                }
                model.saw(Seen::Metrics);
            }
        }

        // After every step.
        let now = world.clock.now();
        assert!(
            model.holders(now).len() <= 1,
            "step {step}: at most one holder"
        );
        assert!(per_snapshot.values().all(|n| *n == 1), "step {step}");
        assert_eq!(
            world.events(),
            witness.len(),
            "step {step}: events are deliveries"
        );
        assert_eq!(world.operator.purge_pending(), model.purge, "step {step}");
        let retained = broker.retained().unwrap();
        assert_eq!(retained.clients, model.connected, "step {step}");
        assert!(!retained.grant_installed, "step {step}");
        // The store is asked once per call of a client with a ticket, and for nobody else.
        assert_eq!(grants.asks(), ticket_calls, "step {step}");
    }
    if drive == Drive::Tickets {
        assert!(
            issued >= 20 && changes >= 50 && ticket_calls >= 500,
            "{issued} tickets, {changes} changes, {ticket_calls} calls"
        );
        assert!(
            reserved >= 20 && reserve_refused >= 1 && reserved_admitted >= 5,
            "{reserved} places taken, {reserve_refused} refused, {reserved_admitted} admitted"
        );
    }

    let missing: Vec<_> = EVERY_OUTCOME
        .iter()
        .filter(|o| !model.seen.contains_key(o))
        .collect();
    assert!(
        missing.is_empty(),
        "outcomes that never occurred: {missing:?}"
    );
    assert!(
        witness.len() >= 20,
        "{} deliveries; outcomes {:?}",
        witness.len(),
        model.seen
    );
}

// ---- 14. real threads ----

#[test]
#[allow(clippy::too_many_lines)] // each thread's steps beside the checks of their log
fn it_21_concurrent_connections_never_deliver_twice_on_one_snapshot_nor_outside_their_grant() {
    const STEPS: usize = 500;
    let world = World::new();
    // Two clients of each kind of grant, the bound of the engine's journals.
    let kinds = [
        Kind::Full,
        Kind::Blind,
        Kind::Without,
        Kind::Reader,
        Kind::Full,
        Kind::Blind,
        Kind::Without,
        Kind::Reader,
    ];
    let broker = world.broker(McpConfig::default(), kinds.len());
    let connections: Vec<BrokerConnection> = kinds
        .iter()
        .map(|kind| broker.connect(kind.grant()).unwrap())
        .collect();
    let clock = world.clock.clone();

    let logs: Vec<(Kind, Vec<(Value, bool)>)> = std::thread::scope(|scope| {
        let handles: Vec<_> = connections
            .into_iter()
            .zip(kinds)
            .enumerate()
            .map(|(thread, (mut conn, kind))| {
                let clock = clock.clone();
                scope.spawn(move || {
                    let mut rng = Rng(0xC0FF_EE00 + u64::try_from(thread).unwrap());
                    // Each action's response, and whether it is a new request rather than a
                    // replay of a recorded one.
                    let mut log: Vec<(Value, bool)> = Vec::new();
                    let mut page: Option<Value> = None;
                    let mut last: Option<(Value, Value)> = None;
                    for step in 0..STEPS {
                        match rng.below(12) {
                            0 => {
                                let _ = conn.acquire();
                            }
                            1 => {
                                let _ = conn.release();
                            }
                            2 => clock.advance(Duration::from_millis(200)),
                            3..=5 => {
                                let observed = observe_with(
                                    &mut conn,
                                    json!({ "include_values": true }),
                                )["structuredContent"]
                                    .clone();
                                if observed["elements"].is_array() {
                                    // Each view is decided under this client's own grant.
                                    assert_eq!(
                                        value_of(&observed).is_some(),
                                        kind.reads_values(),
                                        "a {kind:?} client's view"
                                    );
                                    page = Some(observed);
                                }
                            }
                            6..=9 => {
                                let Some(page) = &page else { continue };
                                let live = rng.chance(80);
                                let id = format!("t{thread}-{step}");
                                let arguments = click(page, &id, live);
                                let response = act(&mut conn, arguments.clone());
                                assert_no_screen_text(&response);
                                log.push((response.clone(), true));
                                last = Some((arguments, response));
                            }
                            _ => {
                                // A retry of this client's last request, whoever holds the lease.
                                let Some((arguments, first)) = last.clone() else {
                                    continue;
                                };
                                let response = act(&mut conn, arguments.clone());
                                assert_no_screen_text(&response);
                                if refused_without_lease(&first) {
                                    // Never recorded: the retry is a new request.
                                    log.push((response.clone(), true));
                                    last = Some((arguments, response));
                                } else {
                                    assert_eq!(
                                        response, first,
                                        "a {kind:?} client's retry replays its own result"
                                    );
                                    log.push((response, false));
                                }
                            }
                        }
                    }
                    conn.close();
                    (kind, log)
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });

    let mut per_snapshot: BTreeMap<String, usize> = BTreeMap::new();
    let mut deliveries = 0;
    for (kind, log) in &logs {
        for (response, _) in log.iter().filter(|(r, new)| *new && delivered(r)) {
            assert!(kind.delivers(), "a {kind:?} client delivered: {response}");
            let snapshot = response["snapshot_id"].as_str().unwrap().to_owned();
            *per_snapshot.entry(snapshot).or_default() += 1;
            deliveries += 1;
        }
    }
    assert!(
        per_snapshot.values().all(|n| *n == 1),
        "a snapshot authorised two deliveries: {per_snapshot:?}"
    );
    assert_eq!(world.events(), deliveries, "the events are the deliveries");
    assert!(deliveries > 0, "something was delivered");
    let refusals = logs
        .iter()
        .flat_map(|(_, log)| log)
        .filter(|(r, _)| refused_without_lease(r))
        .count();
    assert!(refusals > 0, "the lease refused something");
    let replays = logs
        .iter()
        .flat_map(|(_, log)| log)
        .filter(|(_, new)| !new)
        .count();
    assert!(replays > 0, "retries were replayed");
    let retained = broker.retained().unwrap();
    assert!(retained.clients.is_empty());
    assert!(
        !retained.grant_installed,
        "every grant was installed and removed inside one critical section"
    );
}

// ---- CT-12: where a client stands, in `_meta` (ADR-0039, proposed, decision 5) ----

/// A result's `io.ommatix/lease`, if it has one.
fn lease_of(result: &Value) -> Option<&Value> {
    result
        .get("_meta")
        .and_then(|meta| meta.get(LEASE_META_KEY))
}

/// The `io.ommatix/lease` value a test expects.
fn standing(state: &str, number: Option<u64>, position: Option<u64>, age_ms: Option<u64>) -> Value {
    json!({
        "state": state,
        "number": number,
        "position": position,
        "shared": age_ms.is_some(),
        "age_ms": age_ms,
    })
}

#[test]
fn ct_12_a_sole_client_is_silent_until_it_sends_lease_and_is_then_told_it_holds_the_lease() {
    let rig = rig();
    let mut a = rig.connect(Some(full()));
    let observed = observe_with(&mut a, json!({}));
    assert_eq!(lease_of(&observed), None, "{observed}");
    let page = observed["structuredContent"].clone();
    let acted = act_result(&mut a, click(&page, "a1", false));
    assert_eq!(lease_of(&acted), None, "{acted}");
    for lease in ["acquire", "release"] {
        let asked = observe_with(&mut a, json!({ "lease": lease }));
        assert_eq!(asked["isError"], false, "{asked}");
        assert_eq!(
            lease_of(&asked),
            Some(&standing("holder", None, None, None)),
            "the implicit lease has no number: {asked}"
        );
        let page = asked["structuredContent"].clone();
        let acted = act_result(&mut a, click(&page, &format!("after-{lease}"), true));
        assert!(delivered(&acted["structuredContent"]), "{acted}");
        assert_eq!(lease_of(&acted), None, "the action did not ask: {acted}");
    }
    let metrics = call_ok(a.connection(), 1, "get_engine_metrics", json!({}));
    assert_eq!(lease_of(&metrics), None);
}

#[test]
#[allow(clippy::too_many_lines)] // one story of three clients, each step beside its `_meta`
fn ct_12_with_two_clients_every_observation_and_action_says_where_the_client_stands() {
    let rig = rig();
    let mut a = rig.connect(Some(full()));
    let mut b = rig.connect(Some(full()));

    // a's implicit lease became lease 1 when b connected. With nothing published yet, b gets
    // the broker's STALE_SNAPSHOT and its standing; a, the holder, publishes.
    let first = observe_with(&mut b, json!({}));
    assert_eq!(code(&first["structuredContent"]), Some("STALE_SNAPSHOT"));
    assert_eq!(
        lease_of(&first),
        Some(&standing("none", None, None, None)),
        "{first}"
    );
    let held = observe_with(&mut a, json!({}));
    assert_eq!(
        lease_of(&held),
        Some(&standing("holder", Some(1), None, None))
    );
    rig.world.advance(Duration::from_millis(300));

    // b is served a's page, 300 ms old; asking for the lease, it waits first in line.
    let served = observe_with(&mut b, json!({}));
    assert_eq!(
        lease_of(&served),
        Some(&standing("none", None, None, Some(300)))
    );
    assert_eq!(
        served["structuredContent"]["snapshot_id"],
        held["structuredContent"]["snapshot_id"]
    );
    let waiting = observe_with(&mut b, json!({ "lease": "acquire" }));
    assert_eq!(
        lease_of(&waiting),
        Some(&standing("waiting", None, Some(1), Some(300)))
    );
    let mut c = rig.connect(Some(full()));
    let second = observe_with(&mut c, json!({ "lease": "acquire" }));
    assert_eq!(
        lease_of(&second),
        Some(&standing("waiting", None, Some(2), Some(300)))
    );

    // An action is never a shared page; metrics never carry the lease.
    let page = held["structuredContent"].clone();
    let dry = act_result(&mut b, click(&page, "b1", false));
    assert_eq!(dry["structuredContent"]["status"], "simulated");
    assert_eq!(
        lease_of(&dry),
        Some(&standing("waiting", None, Some(1), None))
    );
    let refused = act_result(&mut c, click(&page, "c1", true));
    assert!(refused_without_lease(&refused["structuredContent"]));
    assert_eq!(
        lease_of(&refused),
        Some(&standing("waiting", None, Some(2), None))
    );
    let live = act_result(&mut a, click(&page, "a1", true));
    assert!(delivered(&live["structuredContent"]), "{live}");
    assert_eq!(
        lease_of(&live),
        Some(&standing("holder", Some(1), None, None))
    );
    let metrics = call_ok(a.connection(), 1, "get_engine_metrics", json!({}));
    assert_eq!(lease_of(&metrics), None);

    // a releases on the wire: the lease passes to b as lease 2 and spends the page; a is served
    // that spent page and b, the new holder, publishes.
    let released = observe_with(&mut a, json!({ "lease": "release" }));
    assert_eq!(
        lease_of(&released),
        Some(&standing("none", None, None, Some(300)))
    );
    let stale = act_result(&mut b, click(&page, "b2", true));
    assert_eq!(code(&stale["structuredContent"]), Some("STALE_SNAPSHOT"));
    assert_eq!(
        lease_of(&stale),
        Some(&standing("holder", Some(2), None, None))
    );
    let fresh = observe_with(&mut b, json!({}));
    assert_eq!(
        lease_of(&fresh),
        Some(&standing("holder", Some(2), None, None))
    );
    assert_ne!(
        fresh["structuredContent"]["snapshot_id"],
        page["snapshot_id"]
    );
    let moved_up = observe_with(&mut c, json!({}));
    assert_eq!(
        lease_of(&moved_up),
        Some(&standing("waiting", None, Some(1), Some(0)))
    );

    // b's term ends: c is granted lease 3 when it next enters, and publishes.
    rig.world.advance(TERM);
    let turn = observe_with(&mut c, json!({}));
    assert_eq!(
        lease_of(&turn),
        Some(&standing("holder", Some(3), None, None))
    );
    let after = observe_with(&mut b, json!({}));
    assert_eq!(
        lease_of(&after),
        Some(&standing("none", None, None, Some(0)))
    );

    // Down to one client, which never asked: silent again.
    drop(b);
    drop(c);
    let alone = observe_with(&mut a, json!({}));
    assert_eq!(lease_of(&alone), None, "{alone}");
}

#[test]
fn ct_12_what_the_lease_table_refuses_is_told_in_meta_and_the_observation_is_answered() {
    let rig = rig();
    let mut a = rig.connect(Some(full()));
    let mut b = rig.connect(Some(full()));
    // The holder renews while nobody waits.
    let renewed = observe_with(&mut a, json!({ "lease": "acquire" }));
    assert_eq!(
        lease_of(&renewed),
        Some(&standing("holder", Some(1), None, None)),
        "a renewal keeps its number"
    );
    assert_eq!(b.acquire(), Ok(Acquired::Queued { position: 1 }));

    // A renewal while b waits is refused by the table: a still holds lease 1 and observes.
    let refused = observe_with(&mut a, json!({ "lease": "acquire" }));
    assert_eq!(refused["isError"], false, "{refused}");
    assert!(refused["structuredContent"]["elements"].is_array());
    assert_eq!(
        lease_of(&refused),
        Some(&standing("holder", Some(1), None, None))
    );
    // c neither holds the lease nor waits, and releases: refused by the table, nothing changes.
    let mut c = rig.connect(Some(full()));
    let not_holder = observe_with(&mut c, json!({ "lease": "release" }));
    assert_eq!(not_holder["isError"], false, "{not_holder}");
    assert_eq!(
        lease_of(&not_holder),
        Some(&standing("none", None, None, Some(0)))
    );
    // b asks again and keeps its place.
    let again = observe_with(&mut b, json!({ "lease": "acquire" }));
    assert_eq!(
        lease_of(&again),
        Some(&standing("waiting", None, Some(1), Some(0)))
    );
}

#[test]
fn ct_12_a_waiter_that_releases_leaves_the_queue_and_asks_again_at_the_back() {
    let rig = rig();
    let mut a = rig.connect(Some(full()));
    let mut b = rig.connect(Some(full()));
    let mut c = rig.connect(Some(full()));
    let mut d = rig.connect(Some(full()));
    let a_page = observe_with(&mut a, json!({}))["structuredContent"].clone();
    for (conn, position) in [(&mut b, 1), (&mut c, 2), (&mut d, 3)] {
        let asked = observe_with(conn, json!({ "lease": "acquire" }));
        assert_eq!(
            lease_of(&asked),
            Some(&standing("waiting", None, Some(position), Some(0)))
        );
    }

    // b leaves the queue: it is told it neither holds nor waits; the others move up one place.
    let left = observe_with(&mut b, json!({ "lease": "release" }));
    assert_eq!(left["isError"], false, "{left}");
    assert_eq!(
        lease_of(&left),
        Some(&standing("none", None, None, Some(0)))
    );
    // A waiter leaving passes the lease to nobody and spends nothing: the holder still delivers
    // on the snapshot it already has.
    let held = act(&mut a, click(&a_page, "a1", true));
    assert!(
        delivered(&held),
        "a waiter's leaving spent the snapshot: {held}"
    );
    for (conn, position) in [(&mut c, 1), (&mut d, 2)] {
        let moved = observe_with(conn, json!({}));
        assert_eq!(
            lease_of(&moved),
            Some(&standing("waiting", None, Some(position), Some(0)))
        );
    }
    // b asks again and waits at the back.
    let back = observe_with(&mut b, json!({ "lease": "acquire" }));
    assert_eq!(
        lease_of(&back),
        Some(&standing("waiting", None, Some(3), Some(0)))
    );

    // a's term ends: the lease goes to c, which waited first, not to b, which had been first.
    rig.world.advance(TERM);
    let turn = observe_with(&mut c, json!({}));
    assert_eq!(
        lease_of(&turn),
        Some(&standing("holder", Some(2), None, None))
    );
    let behind = observe_with(&mut b, json!({}));
    assert_eq!(
        lease_of(&behind),
        Some(&standing("waiting", None, Some(2), Some(0)))
    );
    // c releases on the wire: the lease passes to d, then b is first.
    let _ = observe_with(&mut c, json!({ "lease": "release" }));
    let next = observe_with(&mut d, json!({}));
    assert_eq!(
        lease_of(&next),
        Some(&standing("holder", Some(3), None, None))
    );
    let page = next["structuredContent"].clone();
    assert!(delivered(&act(&mut d, click(&page, "d1", true))));
    let first = observe_with(&mut b, json!({}));
    assert_eq!(
        lease_of(&first),
        Some(&standing("waiting", None, Some(1), Some(0)))
    );
    assert_eq!(rig.world.events(), 2, "a's delivery and d's");
}

#[test]
fn ct_12_with_nothing_published_a_waiter_gets_stale_snapshot_and_its_standing() {
    let rig = rig();
    let a = rig.connect(Some(full()));
    let mut b = rig.connect(Some(full()));
    assert!(matches!(a.acquire(), Ok(Acquired::Renewed { number: 1 })));
    let nothing = observe_with(&mut b, json!({ "lease": "acquire" }));
    assert_eq!(nothing["isError"], true, "{nothing}");
    assert_eq!(
        code(&nothing["structuredContent"]),
        Some("STALE_SNAPSHOT"),
        "{nothing}"
    );
    assert_eq!(
        lease_of(&nothing),
        Some(&standing("waiting", None, Some(1), None)),
        "no page was served"
    );
    let lease = lease_of(&nothing).unwrap();
    assert_eq!(lease["shared"], false);
    assert_eq!(lease["age_ms"], Value::Null);
    common::assert_valid("lease.meta", lease);
}

#[test]
fn ct_12_lease_is_applied_before_the_observation_and_goes_with_a_cursor() {
    let rig = rig();
    let mut a = rig.connect(Some(full()));
    let mut b = rig.connect(Some(full()));
    let first = observe_with(&mut a, json!({ "limit": 1 }))["structuredContent"].clone();
    let cursor = first["next_cursor"].clone();
    assert!(cursor.is_string(), "{first}");

    // b waits and reads the second page of a's snapshot through the cursor.
    let paged = observe_with(
        &mut b,
        json!({ "limit": 1, "cursor": cursor, "lease": "acquire" }),
    );
    assert_eq!(paged["isError"], false, "{paged}");
    assert_eq!(
        paged["structuredContent"]["snapshot_id"],
        first["snapshot_id"]
    );
    assert_ne!(
        paged["structuredContent"]["elements"], first["elements"],
        "the page the cursor names"
    );
    assert_eq!(
        lease_of(&paged),
        Some(&standing("waiting", None, Some(1), Some(0)))
    );

    // a's term ends; b's next `acquire` finds the lease passed to it before it observes, so
    // this very observation publishes a new snapshot.
    rig.world.advance(TERM);
    let granted = observe_with(&mut b, json!({ "lease": "acquire" }));
    assert_eq!(
        lease_of(&granted),
        Some(&standing("holder", Some(2), None, None))
    );
    assert_ne!(
        granted["structuredContent"]["snapshot_id"],
        first["snapshot_id"]
    );
    let page = granted["structuredContent"].clone();
    assert!(delivered(&act(&mut b, click(&page, "b1", true))));
}

/// A window with many labelled buttons: its first page does not fit in a 4 KiB message.
fn crowded_scene() -> FixtureScene {
    let mut scene = FixtureScene::new(640, 640);
    for i in 0..40_u32 {
        let y = f64::from(i) * 15.0;
        scene.add_control(confirmed(Role::Button, bx(10.0, y, 600.0, y + 12.0)));
        scene.add_word(
            format!("Button-number-{i:02}-with-a-long-label-for-size"),
            bx(15.0, y + 1.0, 590.0, y + 11.0),
        );
    }
    scene
}

#[test]
fn ct_12_an_observation_too_large_for_one_message_keeps_its_lease_meta() {
    let world = World::with_scene(crowded_scene());
    let config = McpConfig {
        max_message_bytes: 4096,
        ..McpConfig::default()
    };
    let broker = world.broker(config, 8);
    let mut a = broker.connect(Some(full())).unwrap();
    let mut b = broker.connect(Some(full())).unwrap();
    let too_large = observe_with(&mut a, json!({}));
    assert_eq!(
        code(&too_large["structuredContent"]),
        Some("LIMIT_EXCEEDED")
    );
    assert_eq!(
        lease_of(&too_large),
        Some(&standing("holder", Some(1), None, None))
    );
    // Non-holders whose shared page is too large: the lease was applied and each client learns
    // where it stands, but the error carries no page, so no shared page and no age (R-U4c-1).
    // Time passes first, so that a page's age copied onto the error would not be 0.
    let mut c = broker.connect(Some(full())).unwrap();
    world.advance(Duration::from_millis(300));
    let asked = observe_with(&mut b, json!({ "lease": "acquire" }));
    assert_eq!(asked["isError"], true, "{asked}");
    assert_eq!(code(&asked["structuredContent"]), Some("LIMIT_EXCEEDED"));
    assert_eq!(
        lease_of(&asked),
        Some(&standing("waiting", None, Some(1), None)),
        "the lease was applied, and the client learns where it stands"
    );
    let plain = observe_with(&mut c, json!({}));
    assert_eq!(code(&plain["structuredContent"]), Some("LIMIT_EXCEEDED"));
    assert_eq!(lease_of(&plain), Some(&standing("none", None, None, None)));
    // The holder's own page, too large again.
    let again = observe_with(&mut a, json!({}));
    assert_eq!(code(&again["structuredContent"]), Some("LIMIT_EXCEEDED"));
    assert_eq!(
        lease_of(&again),
        Some(&standing("holder", Some(1), None, None))
    );
    for result in [&too_large, &asked, &plain, &again] {
        common::assert_valid("lease.meta", lease_of(result).unwrap());
    }
    // The stdio server's own LIMIT_EXCEEDED carries no lease.
    let mut stdio = world.server(config).connect();
    let response = call_ok(
        &mut stdio,
        1,
        "observe_screen",
        json!({ "lease": "acquire" }),
    );
    assert_eq!(code(&response["structuredContent"]), Some("LIMIT_EXCEEDED"));
    assert_eq!(lease_of(&response), None);
}

// ---- CT-13: the stdio server accepts `lease` and changes nothing ----

/// One modern `tools/call` line.
fn tool_line(id: u64, name: &str, arguments: &Value) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": { "_meta": modern_meta(), "name": name, "arguments": arguments } })
    .to_string()
}

#[test]
fn ct_13_the_stdio_server_accepts_lease_and_answers_byte_for_byte_as_without_it() {
    {
        let config = McpConfig::default();
        let (with_world, without_world) = (World::new(), World::new());
        let mut with = with_world.server(config).connect();
        let mut without = without_world.server(config).connect();
        let mut id = 0;
        let mut both = |name: &str, plain: Value, lease: Option<&str>| -> Value {
            id += 1;
            let mut asked = plain.clone();
            if let Some(lease) = lease {
                asked["lease"] = json!(lease);
            }
            let line = with.handle_message(tool_line(id, name, &asked).as_bytes());
            let other = without.handle_message(tool_line(id, name, &plain).as_bytes());
            assert_eq!(line, other, "{name} with lease {lease:?}");
            let response: Value = serde_json::from_str(&line.unwrap()).unwrap();
            assert_eq!(lease_of(&response["result"]), None, "{response}");
            response["result"].clone()
        };
        let first =
            both("observe_screen", json!({ "limit": 2 }), Some("acquire"))["structuredContent"]
                .clone();
        let cursor = first["next_cursor"].clone();
        both(
            "observe_screen",
            json!({ "limit": 2, "cursor": cursor }),
            Some("release"),
        );
        let page = both(
            "observe_screen",
            json!({ "include_values": true }),
            Some("release"),
        )["structuredContent"]
            .clone();
        both("execute_action", click(&page, "dry", false), None);
        assert!(delivered(
            &both("execute_action", click(&page, "live", true), None)["structuredContent"]
        ));
        both("observe_screen", json!({}), Some("acquire"));
        both("get_engine_metrics", json!({}), None);
        // The invalid value is refused on the stdio server too.
        let mut bad = with_world.server(config).connect();
        let refused = call(&mut bad, 1, "observe_screen", json!({ "lease": "x" }));
        assert_eq!(error_code(&refused), -32602, "{refused}");
    }
}

// ---- the blocking loop agrees with the asynchronous one (ADR-0015, ADR-0043) ----

/// A reader that hands out at most `chunk` bytes per read and fails once it reaches `fails_at`.
struct Trickle {
    data: Vec<u8>,
    at: usize,
    chunk: usize,
    fails_at: Option<usize>,
}

impl Trickle {
    fn new(data: &[u8], chunk: usize, fails_at: Option<usize>) -> Self {
        Self {
            data: data.to_vec(),
            at: 0,
            chunk,
            fails_at,
        }
    }

    /// The range of `data` the next read hands out, at most `room` bytes.
    fn take(&mut self, room: usize) -> io::Result<std::ops::Range<usize>> {
        if self.fails_at.is_some_and(|end| self.at >= end) {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionReset,
                "the test reader fails",
            ));
        }
        let end = self.fails_at.unwrap_or(usize::MAX).min(self.data.len());
        let n = self.chunk.min(room).min(end - self.at);
        let range = self.at..self.at + n;
        self.at += n;
        Ok(range)
    }
}

impl io::Read for Trickle {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let range = self.take(buf.len())?;
        let n = range.len();
        buf[..n].copy_from_slice(&self.data[range]);
        Ok(n)
    }
}

impl AsyncRead for Trickle {
    fn poll_read(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        Poll::Ready(
            this.take(buf.remaining())
                .map(|range| buf.put_slice(&this.data[range])),
        )
    }
}

/// A writer that keeps what it is given and fails once it holds `budget` bytes.
struct Sink {
    out: Vec<u8>,
    budget: Option<usize>,
}

impl Sink {
    fn new(budget: Option<usize>) -> Self {
        Self {
            out: Vec::new(),
            budget,
        }
    }

    fn accept(&mut self, buf: &[u8]) -> io::Result<usize> {
        let room = self
            .budget
            .map_or(usize::MAX, |budget| budget.saturating_sub(self.out.len()));
        if room == 0 && !buf.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "the test writer fails",
            ));
        }
        let n = buf.len().min(room);
        self.out.extend_from_slice(&buf[..n]);
        Ok(n)
    }
}

impl io::Write for Sink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.accept(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl AsyncWrite for Sink {
    fn poll_write(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Poll::Ready(self.get_mut().accept(buf))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Loop {
    Asynchronous,
    Blocking,
}

/// One stream and how its two ends behave.
#[derive(Debug, Clone)]
struct Stream {
    input: Vec<u8>,
    chunk: usize,
    read_fails_at: Option<usize>,
    write_budget: Option<usize>,
}

impl Stream {
    fn plain(input: Vec<u8>, chunk: usize) -> Self {
        Self {
            input,
            chunk,
            read_fails_at: None,
            write_budget: None,
        }
    }
}

/// What one loop did with a stream, on a fresh broker: what it wrote, how it ended, what the
/// broker retains afterwards, what reached the desktop, and whether the handshake's ticket is
/// spent.
#[derive(Debug, PartialEq, Eq)]
struct Run {
    output: Vec<u8>,
    ended: Result<Option<Admission>, io::ErrorKind>,
    retained: BrokerState,
    events: usize,
    captures: usize,
    spent: bool,
}

/// The ticket the loop runs' store lists with [`full`].
fn listed_ticket() -> String {
    ticket(1)
}

/// Serves `stream` with one loop on a fresh broker: a client connected with [`full`], or, with
/// `handshake`, a client admitted by the stream's first line.
fn run_loop(which: Loop, handshake: bool, config: McpConfig, stream: &Stream) -> Run {
    let world = World::new();
    let grants = Arc::new(Grants::default());
    grants.set(&listed_ticket(), Some(full()));
    let broker = world.ticket_broker_with(config, grants, 8);
    let reader = Trickle::new(&stream.input, stream.chunk, stream.read_fails_at);
    let mut sink = Sink::new(stream.write_budget);
    let ended = match (which, handshake) {
        (Loop::Blocking, false) => broker
            .connect(Some(full()))
            .unwrap()
            .serve_sync(reader, &mut sink)
            .map(|()| None),
        (Loop::Blocking, true) => broker
            .serve_sync_with_handshake(reader, &mut sink)
            .map(Some),
        (Loop::Asynchronous, false) => runtime()
            .block_on(
                broker
                    .connect(Some(full()))
                    .unwrap()
                    .serve(reader, &mut sink),
            )
            .map(|()| None),
        (Loop::Asynchronous, true) => runtime()
            .block_on(broker.serve_with_handshake(reader, &mut sink))
            .map(Some),
    }
    .map_err(|error| error.kind());
    let retained = broker.retained().expect("the broker is available");
    let spent = broker.admit(listed_ticket().into_bytes()).err() == Some(BrokerError::Refused);
    Run {
        output: sink.out,
        ended,
        retained,
        events: world.events(),
        captures: world.captures(),
        spent,
    }
}

/// Runs both loops and checks that they agree, byte for byte and in the state they leave.
fn both_loops(handshake: bool, config: McpConfig, stream: &Stream) -> Run {
    let blocking = run_loop(Loop::Blocking, handshake, config, stream);
    let asynchronous = run_loop(Loop::Asynchronous, handshake, config, stream);
    assert_eq!(blocking, asynchronous, "{stream:?}");
    blocking
}

/// A session of every kind of line, with a delivery, its replay and the stdio server's bounds,
/// ended alternately by `\r\n` and `\n`. The page the actions cite is learnt on a probe world,
/// which publishes the same identifiers as every fresh world.
fn scripted_stream() -> Vec<u8> {
    let prefix = [
        padded_request(1, 300),
        tool_line(2, "observe_screen", &json!({ "limit": 2 })),
        tool_line(3, "observe_screen", &json!({ "include_values": true })),
    ];
    let world = World::new();
    let broker = world.broker(McpConfig::default(), 8);
    let mut probe = broker.connect(Some(full())).unwrap();
    let mut last = None;
    for line in &prefix {
        last = probe.connection().handle_message(line.as_bytes());
    }
    let page =
        serde_json::from_str::<Value>(&last.unwrap()).unwrap()["result"]["structuredContent"]
            .clone();
    let mut lines = prefix.to_vec();
    lines.extend([
        tool_line(4, "execute_action", &click(&page, "dry", false)),
        tool_line(5, "execute_action", &click(&page, "live", true)),
        tool_line(6, "execute_action", &click(&page, "live", true)),
        tool_line(7, "get_engine_metrics", &json!({})),
        tool_line(8, "execute_action", &json!({ "x": 1 })),
        "not json".to_owned(),
        r#"{"jsonrpc":"2.0","method":"notifications/cancelled"}"#.to_owned(),
        "   ".to_owned(),
        "x".repeat(DEFAULT_MAX_MESSAGE_BYTES + 10),
        format!("\u{feff}{}", padded_request(9, 300)),
    ]);
    let mut input = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        input.extend_from_slice(line.as_bytes());
        input.extend_from_slice(if i % 2 == 0 { b"\r\n" } else { b"\n" });
    }
    input
}

#[test]
fn it_22_the_blocking_loop_serves_a_scripted_session_byte_for_byte_as_the_asynchronous_loop() {
    let script = scripted_stream();
    for handshake in [false, true] {
        for chunk in [1, 7, 8192] {
            let mut input = Vec::new();
            if handshake {
                input.extend_from_slice(listed_ticket().as_bytes());
                input.push(b'\n');
            }
            input.extend_from_slice(&script);
            let run = both_loops(
                handshake,
                McpConfig::default(),
                &Stream::plain(input, chunk),
            );
            assert_eq!(run.ended, Ok(handshake.then_some(Admission::Served)));
            let lines = served_lines(run.output);
            assert_eq!(lines.len(), 11, "{lines:?}");
            let responses: Vec<Value> = lines
                .iter()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect();
            assert_eq!(
                value_of(&responses[2]["result"]["structuredContent"]),
                Some(FIELD_VALUE)
            );
            assert!(delivered(&responses[4]["result"]["structuredContent"]));
            assert_eq!(
                responses[5]["result"]["structuredContent"],
                responses[4]["result"]["structuredContent"],
                "the retry replays"
            );
            assert_eq!(error_code(&responses[7]), -32602);
            assert_eq!(error_code(&responses[8]), -32700);
            assert_eq!(error_code(&responses[9]), -32600, "oversized");
            assert_eq!(responses[10]["id"], 9, "the stream recovers");
            assert_eq!(run.events, 1, "one delivery");
            assert!(run.retained.clients.is_empty(), "the client left");
            assert_eq!(run.retained.engine["snapshots"], 0, "the last one purged");
            assert_eq!(run.spent, handshake, "the handshake spent its ticket");
        }
    }
}

#[test]
#[allow(clippy::too_many_lines)] // one generator: each kind of line beside the others
fn it_22_the_blocking_and_asynchronous_loops_agree_on_generated_byte_streams() {
    const CASES: usize = 160;
    // The smallest limit, so that oversized lines stay cheap.
    let config = McpConfig {
        legacy_enabled: false,
        max_message_bytes: 4096,
    };
    let limit = config.message_limit();
    let mut rng = Rng(0x0B10_C4ED);
    let mut endings: BTreeMap<String, usize> = BTreeMap::new();
    for case in 0..CASES {
        let handshake = rng.chance(50);
        let mut input = Vec::new();
        if handshake {
            let line = match rng.below(5) {
                0 | 1 => listed_ticket(),
                2 => String::new(),
                3 => ticket(2),
                _ => "not a ticket".to_owned(),
            };
            input.extend_from_slice(line.as_bytes());
            input.extend_from_slice(if rng.chance(30) { b"\r\n" } else { b"\n" });
        }
        let mut id = 0_u64;
        for _ in 0..rng.below(8) {
            id += 1;
            let line: Vec<u8> = match rng.below(10) {
                0 | 1 => tool_line(
                    id,
                    "observe_screen",
                    &json!({ "include_values": rng.chance(50) }),
                )
                .into_bytes(),
                2 => tool_line(id, "get_engine_metrics", &json!({})).into_bytes(),
                3 => padded_request(id, 300).into_bytes(),
                4 => padded_request(id, limit).into_bytes(),
                5 => vec![b'x'; limit + 1 + rng.below(3 * limit)],
                6 => b"{not json".to_vec(),
                7 => tool_line(id, "execute_action", &json!({ "x": 1 })).into_bytes(),
                8 => br#"{"jsonrpc":"2.0","method":"notifications/cancelled"}"#.to_vec(),
                _ => b"   ".to_vec(),
            };
            input.extend_from_slice(&line);
            input.extend_from_slice(if rng.chance(30) { b"\r\n" } else { b"\n" });
        }
        match rng.below(4) {
            // A final line without its terminator.
            0 => input.extend_from_slice(padded_request(99, 300).as_bytes()),
            // An oversized tail at the end of input.
            1 => input.extend_from_slice(&vec![b'y'; limit + 5]),
            _ => {}
        }
        // An early end of input, anywhere, mid-line included.
        if rng.chance(25) && !input.is_empty() {
            let at = rng.below(input.len());
            input.truncate(at);
        }
        let length = input.len();
        let stream = Stream {
            input,
            chunk: [1, 3, 64, 8192][rng.below(4)],
            read_fails_at: rng.chance(15).then(|| rng.below(length + 1)),
            write_budget: rng.chance(20).then(|| rng.below(3_000)),
        };
        let run = both_loops(handshake, config, &stream);
        let ending = match &run.ended {
            Ok(None) => "served".to_owned(),
            Ok(Some(admission)) => format!("{admission:?}"),
            Err(kind) => format!("{kind:?}"),
        };
        *endings.entry(ending).or_default() += 1;
        assert!(run.retained.clients.is_empty(), "case {case}");
        assert_eq!(run.retained.engine["snapshots"], 0, "case {case}");
        assert!(!run.retained.grant_installed, "case {case}");
    }
    for ending in [
        "served",
        "Served",
        "Refused(Refused)",
        "BrokenPipe",
        "ConnectionReset",
    ] {
        assert!(endings.contains_key(ending), "{ending} never: {endings:?}");
    }
}

// ---- grants asked on every call (ADR-0040, decision 5) ----

/// An observation with values asked for: its page.
fn see(conn: &mut BrokerConnection) -> Value {
    observe_with(conn, json!({ "include_values": true }))["structuredContent"].clone()
}

#[test]
fn it_23_a_grant_withdrawn_or_changed_in_the_store_takes_effect_at_the_clients_next_call() {
    let world = World::new();
    let grants = Arc::new(Grants::default());
    let broker = world.ticket_broker(grants.clone(), 8);
    let presented = ticket(1);
    grants.set(&presented, Some(full()));
    let mut conn = broker.admit(presented.clone().into_bytes()).unwrap();
    assert_eq!(grants.asks(), 0, "the handshake asks nothing");

    let page = see(&mut conn);
    assert_eq!(value_of(&page), Some(FIELD_VALUE));
    assert!(delivered(&act(&mut conn, click(&page, "g1", true))));
    assert_eq!(grants.asks(), 2, "once per call");

    // Withdrawn: the next observation hides values and the next live action is refused.
    grants.set(&presented, None);
    let page = see(&mut conn);
    assert_eq!(value_of(&page), None);
    let refused = act(&mut conn, click(&page, "g2", true));
    assert_eq!(code(&refused), Some("POLICY_DENIED"), "{refused}");
    assert!(!refused_without_lease(&refused), "the gate's refusal");
    assert_eq!(world.events(), 1);

    // Restored: the call after that passes.
    grants.set(&presented, Some(full()));
    let page = see(&mut conn);
    assert_eq!(value_of(&page), Some(FIELD_VALUE));
    assert!(delivered(&act(&mut conn, click(&page, "g3", true))));
    assert_eq!(world.events(), 2);

    // Changed: the application removed from the grant.
    grants.set(
        &presented,
        Some(Grant {
            applications: BTreeSet::new(),
            ..full()
        }),
    );
    let page = see(&mut conn);
    let refused = act(&mut conn, click(&page, "g4", true));
    assert_eq!(code(&refused), Some("POLICY_DENIED"), "{refused}");
    assert_eq!(world.events(), 2);
    grants.set(&presented, Some(full()));
    let page = see(&mut conn);
    assert!(delivered(&act(&mut conn, click(&page, "g5", true))));
    assert_eq!(world.events(), 3);

    // Every tool call asks once; a request that never reaches a tool asks nothing.
    metrics(&mut conn);
    let invalid = call(conn.connection(), 9, "execute_action", json!({ "x": 1 }));
    assert_eq!(error_code(&invalid), -32602);
    common::modern(conn.connection(), 10, "tools/list", json!({}));
    assert_eq!(grants.asks(), 11);
    let asked = grants.asked.lock().unwrap().clone();
    assert!(asked.iter().all(|hash| *hash == sha256(&presented)));
    assert!(!broker.retained().unwrap().grant_installed);
}

/// A store that checks, at every question, that the broker's lock is held: the broker's
/// non-blocking [`Broker::try_retained`] must find the lock taken. No thread, no wait.
#[derive(Default)]
struct Probing {
    broker: Mutex<Option<Broker>>,
    held: Mutex<Vec<bool>>,
}

impl GrantStore for Probing {
    fn grant(&self, _: &[u8; 32]) -> Option<Grant> {
        let broker = self
            .broker
            .lock()
            .unwrap()
            .clone()
            .expect("the broker is set");
        self.held
            .lock()
            .unwrap()
            .push(broker.try_retained().is_none());
        Some(full())
    }
}

#[test]
fn it_23_the_store_is_asked_once_per_call_inside_the_brokers_one_lock() {
    let world = World::new();
    let probing = Arc::new(Probing::default());
    let broker = world.ticket_broker(probing.clone(), 8);
    *probing.broker.lock().unwrap() = Some(broker.clone());
    let mut conn = broker.admit(ticket(1).into_bytes()).unwrap();
    assert!(broker.try_retained().is_some(), "free between calls");
    let page = observe(&mut conn);
    act(&mut conn, click(&page, "l1", false));
    metrics(&mut conn);
    assert_eq!(*probing.held.lock().unwrap(), vec![true, true, true]);
    assert!(
        broker.try_retained().is_some(),
        "free again, and not poisoned"
    );
    // The store holds the broker: break the cycle.
    probing.broker.lock().unwrap().take();
}

#[test]
fn it_23_a_client_connected_with_a_grant_handed_in_is_never_looked_up_in_the_store() {
    let world = World::new();
    let grants = Arc::new(Grants::default());
    grants.set(&ticket(1), Some(full()));
    let broker = world.ticket_broker(grants.clone(), 8);
    let mut handed = broker.connect(Some(full())).unwrap();
    let page = see(&mut handed);
    assert_eq!(value_of(&page), Some(FIELD_VALUE));
    assert!(delivered(&act(&mut handed, click(&page, "h1", true))));
    metrics(&mut handed);
    handed.close();
    // An empty handshake: no ticket, no grant, nothing asked.
    let mut empty = broker.admit(Vec::new()).unwrap();
    let page = see(&mut empty);
    assert_eq!(value_of(&page), None);
    let refused = act(&mut empty, click(&page, "h2", true));
    assert_eq!(code(&refused), Some("POLICY_DENIED"), "{refused}");
    assert_eq!(grants.asks(), 0);
    assert_eq!(world.events(), 1);
}

#[test]
fn it_23_a_store_that_lists_nothing_or_panics_grants_nothing_and_the_broker_keeps_serving() {
    for panics in [false, true] {
        let world = World::new();
        let grants = Arc::new(Grants::default());
        grants.panics.store(panics, Ordering::SeqCst);
        let broker = world.ticket_broker(grants.clone(), 8);
        let mut ticketed = broker.admit(ticket(1).into_bytes()).unwrap();
        let page = see(&mut ticketed);
        assert_eq!(value_of(&page), None, "panics {panics}");
        let refused = act(&mut ticketed, click(&page, "p1", true));
        assert_eq!(code(&refused), Some("POLICY_DENIED"), "{refused}");
        assert!(!refused_without_lease(&refused));
        assert_eq!(grants.asks(), 2);
        let retained = broker.retained().expect("the broker is still available");
        assert!(!retained.grant_installed);

        // Another client goes on, while the first stays connected.
        let mut other = broker.connect(Some(full())).unwrap();
        assert_eq!(ticketed.acquire(), Ok(Acquired::Renewed { number: 1 }));
        ticketed.release().unwrap();
        assert!(matches!(other.acquire(), Ok(Acquired::Granted { .. })));
        let page = see(&mut other);
        assert_eq!(value_of(&page), Some(FIELD_VALUE));
        assert!(delivered(&act(&mut other, click(&page, "p2", true))));
        let served = see(&mut ticketed);
        assert_eq!(served["snapshot_id"], page["snapshot_id"]);
        assert_eq!(value_of(&served), None);
        assert_eq!(world.events(), 1);
        assert_eq!(grants.asks(), 3);
        assert!(broker.retained().is_some());
    }
}

// ---- the ticket handshake (ADR-0040 decision 3, ADR-0043 decision 9) ----

/// Serves `input` with a handshake on one loop of `broker`: how it ended and what was written.
fn shake(broker: &Broker, input: &[u8], which: Loop) -> (Admission, Vec<u8>) {
    let mut sink = Sink::new(None);
    let reader = Trickle::new(input, 5, None);
    let admission = match which {
        Loop::Blocking => broker.serve_sync_with_handshake(reader, &mut sink),
        Loop::Asynchronous => runtime().block_on(broker.serve_with_handshake(reader, &mut sink)),
    }
    .expect("no I/O error");
    (admission, sink.out)
}

/// A handshake line followed by an observation that asks for values.
fn handshake_then_observe(line: &[u8]) -> Vec<u8> {
    let mut input = line.to_vec();
    input.push(b'\n');
    input.extend_from_slice(
        tool_line(1, "observe_screen", &json!({ "include_values": true })).as_bytes(),
    );
    input.push(b'\n');
    input
}

/// A fresh broker with a bound of one client and a store that lists [`listed_ticket`].
fn one_client_broker() -> (World, Arc<Grants>, Broker) {
    let world = World::new();
    let grants = Arc::new(Grants::default());
    grants.set(&listed_ticket(), Some(full()));
    let broker = world.ticket_broker(grants.clone(), 1);
    (world, grants, broker)
}

#[test]
fn it_24_a_handshake_admits_a_listed_ticket_an_unlisted_one_and_an_empty_line() {
    let (listed, unlisted) = (listed_ticket(), ticket(2));
    let at_most = "Z".repeat(TICKET_MAX_LEN);
    let at_least = "-".repeat(TICKET_MIN_LEN);
    let mut crlf = listed.clone().into_bytes();
    crlf.push(b'\r');
    let admitted: [(&[u8], bool); 6] = [
        (listed.as_bytes(), true),
        (unlisted.as_bytes(), false),
        (b"", false),
        (at_most.as_bytes(), true),
        (at_least.as_bytes(), true),
        (&crlf, true),
    ];
    for (line, values) in admitted {
        for which in [Loop::Asynchronous, Loop::Blocking] {
            let (_world, grants, broker) = one_client_broker();
            grants.set(&at_most, Some(full()));
            grants.set(&at_least, Some(full()));
            let (admission, output) = shake(&broker, &handshake_then_observe(line), which);
            assert_eq!(admission, Admission::Served, "{line:?}");
            let lines = served_lines(output);
            assert_eq!(lines.len(), 1);
            let page =
                serde_json::from_str::<Value>(&lines[0]).unwrap()["result"]["structuredContent"]
                    .clone();
            assert_eq!(value_of(&page).is_some(), values, "{line:?} {which:?}");
            assert_eq!(grants.asks(), usize::from(!line.is_empty()));
            assert!(broker.retained().unwrap().clients.is_empty(), "it left");
        }
    }
}

#[test]
fn it_24_a_handshake_of_any_other_form_ends_the_connection_and_grants_nothing() {
    let (_world, _grants, probe) = one_client_broker();
    let limit = probe.config().message_limit();
    let a = "A".repeat(20);
    let listed = listed_ticket();
    let mut refused: Vec<(&str, Vec<u8>)> = vec![
        ("too short", "A".repeat(TICKET_MIN_LEN - 1).into_bytes()),
        ("too long", "A".repeat(TICKET_MAX_LEN + 1).into_bytes()),
        ("a space only", b" ".to_vec()),
        ("a trailing space", format!("{listed} ").into_bytes()),
        (
            "a byte-order mark",
            format!("\u{feff}{listed}").into_bytes(),
        ),
        ("a JSON-RPC message", padded_request(1, 300).into_bytes()),
    ];
    for forbidden in [" ", "+", "/", "=", ".", "\r", "\t", "\0", "\u{e9}"] {
        refused.push((
            "a forbidden character",
            format!("{a}{forbidden}{a}").into_bytes(),
        ));
    }
    let mut non_utf8 = a.clone().into_bytes();
    non_utf8.push(0xFF);
    non_utf8.extend_from_slice(a.as_bytes());
    refused.push(("a byte that is not UTF-8", non_utf8));
    let mut inputs: Vec<(&str, Vec<u8>)> = refused
        .into_iter()
        .map(|(what, line)| (what, handshake_then_observe(&line)))
        .collect();
    inputs.push((
        "over the bound",
        handshake_then_observe(&vec![b'A'; limit + 1]),
    ));
    inputs.push((
        "a listed ticket the input cuts short",
        listed.clone().into_bytes(),
    ));
    inputs.push(("no input", Vec::new()));

    let mut written: BTreeSet<Vec<u8>> = BTreeSet::new();
    for (what, input) in &inputs {
        for which in [Loop::Asynchronous, Loop::Blocking] {
            let (world, grants, broker) = one_client_broker();
            let (admission, output) = shake(&broker, input, which);
            assert_eq!(
                admission,
                Admission::Refused(BrokerError::Refused),
                "{what} {which:?}"
            );
            written.insert(output);
            let retained = broker.retained().unwrap();
            assert!(retained.clients.is_empty(), "{what}: no client entry");
            assert_eq!(grants.asks(), 0, "{what}");
            assert_eq!(world.captures(), 0, "{what}: no MCP message was read");
            // The bound on clients was not consumed, and nothing was spent.
            let admitted = broker
                .admit(listed.clone().into_bytes())
                .unwrap_or_else(|e| panic!("{what}: {e:?}"));
            admitted.close();
        }
    }
    assert_eq!(
        written,
        BTreeSet::from([Vec::new()]),
        "nothing is written back"
    );

    // The same lines handed to `admit` directly, where they are lines.
    for line in [
        "A".repeat(TICKET_MIN_LEN - 1),
        "A".repeat(TICKET_MAX_LEN + 1),
        format!("{a}+{a}"),
        format!("{a}\r{a}"),
        format!("{a}\0{a}"),
        format!("{listed}\0"),
        // A trailing `\r` is the stream's framing; given directly, it is a character.
        format!("{listed}\r"),
        " ".to_owned(),
    ] {
        assert_eq!(
            probe.admit(line.into_bytes()).err(),
            Some(BrokerError::Refused)
        );
    }
    assert!(probe.retained().unwrap().clients.is_empty());
}

#[test]
fn it_25_a_spent_ticket_is_refused_while_its_first_connection_lasts_and_after_it_left() {
    let world = World::new();
    let grants = Arc::new(Grants::default());
    let listed = listed_ticket();
    let unlisted = ticket(2);
    grants.set(&listed, Some(full()));
    let broker = world.ticket_broker(grants.clone(), 8);
    let invalid = handshake_then_observe(b"not a ticket");
    let (_, invalid_bytes) = shake(&broker, &invalid, Loop::Blocking);

    let refused_again = |round: &str| {
        assert_eq!(
            broker.admit(listed.clone().into_bytes()).err(),
            Some(BrokerError::Refused),
            "{round}"
        );
        for which in [Loop::Asynchronous, Loop::Blocking] {
            let (admission, output) =
                shake(&broker, &handshake_then_observe(listed.as_bytes()), which);
            assert_eq!(admission, Admission::Refused(BrokerError::Refused));
            assert_eq!(
                output, invalid_bytes,
                "{round}: the same bytes as an invalid line"
            );
        }
    };
    let first = broker.admit(listed.clone().into_bytes()).unwrap();
    refused_again("while the first is connected");
    assert_eq!(broker.retained().unwrap().clients.len(), 1);
    first.close();
    refused_again("after it left");
    // An unlisted ticket is spent alike, and listing it afterwards does not revive it.
    broker.admit(unlisted.clone().into_bytes()).unwrap().close();
    grants.set(&unlisted, Some(full()));
    assert_eq!(
        broker.admit(unlisted.into_bytes()).err(),
        Some(BrokerError::Refused)
    );
    // A purge deletes perception state, not the spent tickets.
    world.operator.request_purge();
    broker.admit(Vec::new()).unwrap().close();
    assert!(!world.operator.purge_pending());
    assert_eq!(
        broker.admit(listed.into_bytes()).err(),
        Some(BrokerError::Refused)
    );
    assert!(broker.retained().unwrap().clients.is_empty());
}

#[test]
fn it_25_the_spent_set_is_bounded_and_a_full_set_admits_nobody_new_by_ticket() {
    let world = World::new();
    let grants = Arc::new(Grants::default());
    let broker = world.ticket_broker(grants.clone(), 8);
    let invalid = handshake_then_observe(b"not a ticket");
    let (_, invalid_bytes) = shake(&broker, &invalid, Loop::Asynchronous);
    let flood = u64::try_from(MAX_SPENT_TICKETS).unwrap();
    for n in 0..flood {
        broker
            .admit(ticket(1_000 + n).into_bytes())
            .unwrap_or_else(|e| panic!("ticket {n}: {e:?}"))
            .close();
    }
    let fresh = ticket(1_000 + flood);
    grants.set(&fresh, Some(full()));
    assert_eq!(
        broker.admit(fresh.clone().into_bytes()).err(),
        Some(BrokerError::Refused),
        "a full set admits nobody new by ticket"
    );
    for which in [Loop::Asynchronous, Loop::Blocking] {
        let (admission, output) = shake(&broker, &handshake_then_observe(fresh.as_bytes()), which);
        assert_eq!(admission, Admission::Refused(BrokerError::Refused));
        assert_eq!(output, invalid_bytes);
    }
    assert_eq!(
        broker.admit(ticket(1_000).into_bytes()).err(),
        Some(BrokerError::Refused),
        "a spent one is still refused"
    );
    // An empty handshake is still admitted, without a grant.
    let mut empty = broker.admit(Vec::new()).unwrap();
    assert_eq!(value_of(&see(&mut empty)), None);
    empty.close();
    assert_eq!(grants.asks(), 0);
    assert!(broker.retained().unwrap().clients.is_empty());
}

#[test]
fn it_26_a_ticket_never_appears_in_what_the_broker_writes_returns_or_formats() {
    let world = World::new();
    let grants = Arc::new(Grants::default());
    let broker = world.ticket_broker(grants.clone(), 8);
    let mut seen: Vec<String> = Vec::new();
    let tickets = [ticket(71), ticket(72)];
    for (presented, which) in tickets.iter().zip([Loop::Asynchronous, Loop::Blocking]) {
        grants.set(presented, Some(full()));
        let mut input = handshake_then_observe(presented.as_bytes());
        for line in [
            tool_line(2, "get_engine_metrics", &json!({})),
            tool_line(3, "execute_action", &json!({ "x": 1 })),
            "not json".to_owned(),
            "x".repeat(DEFAULT_MAX_MESSAGE_BYTES + 1),
        ] {
            input.extend_from_slice(line.as_bytes());
            input.push(b'\n');
        }
        let (admission, output) = shake(&broker, &input, which);
        assert_eq!(admission, Admission::Served);
        seen.push(String::from_utf8(output).unwrap());
        seen.push(format!("{admission:?}"));
        // Presented again, spent: the refusal, what `admit` returns, and their formats.
        let (refusal, output) = shake(
            &broker,
            &handshake_then_observe(presented.as_bytes()),
            which,
        );
        seen.push(String::from_utf8(output).unwrap());
        seen.push(format!("{refusal:?}"));
        let error = broker
            .admit(presented.clone().into_bytes())
            .err()
            .expect("spent");
        seen.push(format!("{error:?} {error}"));
        // A connection still open, by the same ticket's twin, while the broker is formatted.
        let mut open = broker.admit(format!("{presented}x").into_bytes()).unwrap();
        observe(&mut open);
        seen.push(format!("{:?}", broker.retained()));
        open.close();
    }
    for error in [
        BrokerError::Refused,
        BrokerError::Lease(LeaseRefusal::TooManyClients),
        BrokerError::Unavailable,
    ] {
        seen.push(format!("{error:?} {error} {:?}", Admission::Refused(error)));
    }
    let seen = seen.join("\n");
    assert!(
        seen.contains("Refused") && seen.contains("jsonrpc"),
        "{seen}"
    );
    for presented in &tickets {
        assert!(!seen.contains(presented.as_str()), "{presented} leaked");
    }
    assert!(!seen.contains("Qv7-Tkt_"), "a ticket's prefix leaked");
    // The store is given the hashes of the tickets presented, never a ticket.
    let hashes: BTreeSet<[u8; 32]> = tickets
        .iter()
        .flat_map(|t| [sha256(t), sha256(&format!("{t}x"))])
        .collect();
    let asked = grants.asked.lock().unwrap().clone();
    assert_ne!(asked.len(), 0);
    assert!(asked.iter().all(|hash| hashes.contains(hash)));
}

#[test]
fn it_29_a_handshake_beyond_the_bound_on_clients_is_refused_and_leaves_no_trace() {
    let world = World::new();
    let grants = Arc::new(Grants::default());
    let (first, second) = (ticket(1), ticket(2));
    grants.set(&first, Some(full()));
    grants.set(&second, Some(full()));
    let broker = world.ticket_broker(grants.clone(), 2);
    let a = broker.admit(first.into_bytes()).unwrap();
    let b = broker.connect(Some(full())).unwrap();
    let before = broker.retained().unwrap();
    let full_house = BrokerError::Lease(LeaseRefusal::TooManyClients);
    assert_eq!(
        broker.admit(second.clone().into_bytes()).err(),
        Some(full_house)
    );
    assert_eq!(broker.admit(Vec::new()).err(), Some(full_house));
    for which in [Loop::Asynchronous, Loop::Blocking] {
        let (admission, output) = shake(&broker, &handshake_then_observe(second.as_bytes()), which);
        assert_eq!(admission, Admission::Refused(full_house));
        assert_eq!(output, Vec::<u8>::new());
    }
    assert_eq!(broker.retained().unwrap(), before);
    assert_eq!(grants.asks(), 0);
    a.close();
    let c = broker
        .admit(second.into_bytes())
        .expect("the refusals spent nothing");
    assert_eq!(
        broker.retained().unwrap().clients,
        BTreeSet::from([b.client(), c.client()])
    );
}

// ---- a handshake does bounded work (R-T1-1, D36) ----

/// A peer that sends `byte` for ever and never a line end, counting what is read from it. Past
/// `cap` bytes it fails, so a handshake that reads on ends the test with an error rather than
/// hanging it.
struct Endless {
    byte: u8,
    read: usize,
    cap: usize,
}

impl Endless {
    fn new(cap: usize) -> Self {
        Self {
            byte: b'A',
            read: 0,
            cap,
        }
    }

    fn take(&mut self, room: usize) -> io::Result<usize> {
        if self.read >= self.cap {
            return Err(io::Error::other("the handshake read past the test's cap"));
        }
        let n = room.min(self.cap - self.read);
        self.read += n;
        Ok(n)
    }
}

impl io::Read for Endless {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.take(buf.len())?;
        buf[..n].fill(self.byte);
        Ok(n)
    }
}

impl AsyncRead for Endless {
    fn poll_read(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        Poll::Ready(
            this.take(buf.remaining())
                .map(|n| buf.put_slice(&vec![this.byte; n])),
        )
    }
}

/// How a handshake is served: by the broker alone, or in a place reserved for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    Unreserved,
    Reserved,
}

/// Serves a handshake from `reader` on one loop, in a reserved place or not.
fn shake_from<R>(broker: &Broker, reader: R, which: Loop, place: Place) -> (Admission, Vec<u8>)
where
    R: io::Read + AsyncRead + Unpin,
{
    let mut sink = Sink::new(None);
    let reservation = match place {
        Place::Reserved => Some(broker.reserve().expect("a place")),
        Place::Unreserved => None,
    };
    let admission = match (which, reservation) {
        (Loop::Blocking, None) => broker.serve_sync_with_handshake(reader, &mut sink),
        (Loop::Blocking, Some(r)) => r.serve_sync_with_handshake(reader, &mut sink),
        (Loop::Asynchronous, None) => {
            runtime().block_on(broker.serve_with_handshake(reader, &mut sink))
        }
        (Loop::Asynchronous, Some(r)) => {
            runtime().block_on(r.serve_with_handshake(reader, &mut sink))
        }
    }
    .expect("no I/O error");
    (admission, sink.out)
}

#[test]
fn it_24_an_endless_handshake_without_a_line_end_is_refused_after_a_bounded_read() {
    for which in [Loop::Asynchronous, Loop::Blocking] {
        for place in [Place::Unreserved, Place::Reserved] {
            let (_world, grants, broker) = one_client_broker();
            let bound = broker.handshake_read_bound();
            let limit = broker.config().message_limit();
            assert_eq!(bound, limit + 1 + 8 * 1024);
            let mut peer = Endless::new(16 * bound);
            let (admission, output) = shake_from(&broker, &mut peer, which, place);
            assert_eq!(
                admission,
                Admission::Refused(BrokerError::Refused),
                "{which:?} {place:?}"
            );
            assert!(
                peer.read > limit && peer.read <= bound,
                "{which:?} {place:?}: {} bytes read, bound {bound}",
                peer.read
            );
            assert_eq!(output, Vec::<u8>::new());
            assert_eq!(grants.asks(), 0);
            assert!(broker.retained().unwrap().clients.is_empty());
            // Nothing was spent and the one place is free again.
            broker
                .reserve()
                .expect("the place is free")
                .admit(listed_ticket().into_bytes())
                .expect("nothing was spent")
                .close();
        }
    }
}

#[test]
fn it_24_an_oversized_handshake_that_ends_with_a_line_end_is_refused_without_reading_the_rest() {
    for which in [Loop::Asynchronous, Loop::Blocking] {
        let (_world, _grants, broker) = one_client_broker();
        let bound = broker.handshake_read_bound();
        let limit = broker.config().message_limit();
        let mut input = vec![b'A'; 3 * limit];
        input.push(b'\n');
        input.extend_from_slice(&handshake_then_observe(listed_ticket().as_bytes()));
        let mut peer = Trickle::new(&input, usize::MAX, None);
        let (admission, output) = shake_from(&broker, &mut peer, which, Place::Unreserved);
        assert_eq!(admission, Admission::Refused(BrokerError::Refused));
        assert!(
            peer.at <= bound,
            "{which:?}: {} of {} bytes read, bound {bound}",
            peer.at,
            input.len()
        );
        assert_eq!(output, Vec::<u8>::new());
        assert!(broker.retained().unwrap().clients.is_empty());
    }
}

#[test]
fn it_24_an_established_connection_still_survives_an_oversized_message_after_its_handshake() {
    for which in [Loop::Asynchronous, Loop::Blocking] {
        let (_world, _grants, broker) = one_client_broker();
        let limit = broker.config().message_limit();
        let mut input = format!("{}\n", listed_ticket()).into_bytes();
        input.extend_from_slice(&vec![b'x'; 3 * limit]);
        input.push(b'\n');
        input.extend_from_slice(padded_request(2, 300).as_bytes());
        input.push(b'\n');
        let (admission, output) = shake_from(&broker, &input[..], which, Place::Reserved);
        assert_eq!(admission, Admission::Served);
        let lines = served_lines(output);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert_eq!(
            error_code(&serde_json::from_str(&lines[0]).unwrap()),
            -32600
        );
        assert_eq!(
            serde_json::from_str::<Value>(&lines[1]).unwrap()["id"],
            2,
            "the connection survived"
        );
    }
}

// ---- reservations: a connection counts from the start (R-T1-1, D36) ----

#[test]
fn it_29_a_reservation_whose_handshake_is_refused_frees_its_place() {
    let (_world, _grants, broker) = one_client_broker();
    let bad = handshake_then_observe(b"not a ticket");
    for which in [Loop::Asynchronous, Loop::Blocking] {
        let (admission, _) = shake_from(&broker, &bad[..], which, Place::Reserved);
        assert_eq!(admission, Admission::Refused(BrokerError::Refused));
        broker.reserve().expect("the place is free again");
    }
    // Refused by `admit`: a malformed line, then a spent ticket.
    let reservation = broker.reserve().unwrap();
    assert_eq!(
        broker.reserve().err(),
        Some(BrokerError::Lease(LeaseRefusal::TooManyClients))
    );
    assert_eq!(
        reservation.admit(b"bad".to_vec()).err(),
        Some(BrokerError::Refused)
    );
    broker.admit(listed_ticket().into_bytes()).unwrap().close();
    let reservation = broker.reserve().unwrap();
    assert_eq!(
        reservation.admit(listed_ticket().into_bytes()).err(),
        Some(BrokerError::Refused),
        "spent"
    );
    broker.reserve().expect("the place is free again");
}

#[test]
fn it_29_reservations_fill_the_bound_and_one_more_is_refused_before_anything_is_read() {
    let world = World::new();
    let grants = Arc::new(Grants::default());
    let broker = world.ticket_broker(grants.clone(), 3);
    let client = broker.connect(Some(full())).unwrap();
    let first = broker.reserve().unwrap();
    let second = broker.reserve().unwrap();
    let full_house = Some(BrokerError::Lease(LeaseRefusal::TooManyClients));
    // No reader exists yet: a listener closes the connection unread.
    assert_eq!(broker.reserve().err(), full_house);
    assert_eq!(broker.connect(Some(full())).err(), full_house);
    assert_eq!(broker.admit(ticket(9).into_bytes()).err(), full_house);
    let empty = handshake_then_observe(b"");
    let (admission, _) = shake_from(&broker, &empty[..], Loop::Blocking, Place::Unreserved);
    assert_eq!(
        admission,
        Admission::Refused(BrokerError::Lease(LeaseRefusal::TooManyClients)),
        "without a reservation the handshake is read, then refused"
    );
    assert_eq!(broker.retained().unwrap().clients.len(), 1);
    drop(first);
    let third = broker
        .reserve()
        .expect("a place freed by a dropped reservation");
    drop((second, third, client));
    let all: Vec<Reservation> = (0..3)
        .map(|_| broker.reserve().expect("all three places are free"))
        .collect();
    assert_eq!(broker.reserve().err(), full_house);
    drop(all);
    broker.reserve().expect("free again");
}

#[test]
fn it_29_a_reservation_dropped_without_a_handshake_frees_its_place() {
    let (_world, _grants, broker) = one_client_broker();
    let reservation = broker.reserve().unwrap();
    assert!(format!("{reservation:?}").starts_with("Reservation"));
    assert_eq!(
        broker.connect(None).err(),
        Some(BrokerError::Lease(LeaseRefusal::TooManyClients))
    );
    drop(reservation);
    broker.connect(None).expect("the place is free").close();
    broker.reserve().expect("the place is free");
}

#[test]
fn it_29_a_reserved_place_goes_to_the_admitted_client_and_is_freed_when_it_leaves() {
    let (_world, grants, broker) = one_client_broker();
    let mut conn = broker
        .reserve()
        .unwrap()
        .admit(listed_ticket().into_bytes())
        .unwrap();
    assert_eq!(value_of(&see(&mut conn)), Some(FIELD_VALUE));
    assert_eq!(grants.asks(), 1);
    assert_eq!(
        broker.reserve().err(),
        Some(BrokerError::Lease(LeaseRefusal::TooManyClients))
    );
    conn.close();
    broker.reserve().expect("freed when the client left");
}

// ---- coverage the QA of T1 asked for ----

#[test]
fn it_25_two_connections_that_present_one_ticket_at_the_same_moment_admit_exactly_one() {
    let world = World::new();
    let grants = Arc::new(Grants::default());
    let broker = world.ticket_broker(grants, 8);
    for n in 0..200 {
        let presented = ticket(5_000 + n);
        let start = std::sync::Barrier::new(2);
        let outcomes: Vec<Result<ClientId, BrokerError>> = thread::scope(|scope| {
            let racers: Vec<_> = (0..2)
                .map(|_| {
                    scope.spawn(|| {
                        start.wait();
                        broker
                            .admit(presented.clone().into_bytes())
                            .map(|conn| conn.client())
                    })
                })
                .collect();
            racers.into_iter().map(|r| r.join().unwrap()).collect()
        });
        let admitted = outcomes.iter().filter(|o| o.is_ok()).count();
        assert_eq!(admitted, 1, "round {n}: {outcomes:?}");
        assert!(
            outcomes.contains(&Err(BrokerError::Refused)),
            "round {n}: {outcomes:?}"
        );
        assert!(broker.retained().unwrap().clients.is_empty());
    }
}

/// A change that narrows the operator's policy.
type Narrowing = fn(&mut LocalPolicy);

#[test]
fn it_23_a_grant_wider_than_the_operators_policy_is_still_bounded_by_the_policy() {
    let wider = Grant {
        applications: BTreeSet::from([APP.to_owned(), "another-app".to_owned()]),
        deliver_input: true,
        read_values: true,
        ..Grant::default()
    };
    let narrow: [(&str, Narrowing); 3] = [
        ("values off", |p| p.include_values = false),
        ("actuation off", |p| p.actuation_enabled = false),
        ("another application", |p| {
            p.allowed_applications = vec!["another-app".to_owned()];
        }),
    ];
    for (what, narrow) in narrow {
        let world = World::new();
        narrow(&mut world.operator.policy());
        let grants = Arc::new(Grants::default());
        grants.set(&listed_ticket(), Some(wider.clone()));
        let broker = world.ticket_broker(grants, 8);
        let mut conn = broker.admit(listed_ticket().into_bytes()).unwrap();
        let page = see(&mut conn);
        let values = world.operator.policy().include_values;
        assert_eq!(value_of(&page).is_some(), values, "{what}");
        let live = act(&mut conn, click(&page, "w1", true));
        if what == "values off" {
            assert!(delivered(&live), "{what}: {live}");
        } else {
            assert_eq!(code(&live), Some("POLICY_DENIED"), "{what}: {live}");
            assert_eq!(world.events(), 0, "{what}");
        }
    }
}

// ---- IT-37 and IT-38: a grant's delivery budget and term (ADR-0040, proposed) ----

/// The broker's refusal once a grant's term has ended (copied from the broker, so that a change
/// of the text fails here).
const TERM_ENDED: &str = "live input is refused: this client's grant has reached the end of its \
                          term; nothing was delivered";
/// The broker's refusal once a grant's delivery budget is spent.
const BUDGET_SPENT: &str = "live input is refused: this client's grant has no delivery left in \
                            its budget; nothing was delivered";
/// The broker's refusal of an action whose kind the client's kinds ceiling does not allow.
const KIND_NOT_GRANTED: &str = "the action is refused: its kind is not one this client's grant \
                                allows; nothing was simulated or delivered";

/// A refusal before the gate with `POLICY_DENIED`, nothing delivered, and exactly `message`.
fn refused_for(structured: &Value, message: &str) -> bool {
    code(structured) == Some("POLICY_DENIED")
        && structured["status"] == "rejected"
        && !delivered(structured)
        && structured["error"]["message"] == message
}

/// A refusal by any of the broker's four limits before the gate.
fn refused_by_the_broker(structured: &Value) -> bool {
    refused_without_lease(structured)
        || refused_for(structured, TERM_ENDED)
        || refused_for(structured, BUDGET_SPENT)
        || refused_for(structured, KIND_NOT_GRANTED)
}

/// Everything the operator's policy allows, with a budget and a term in milliseconds.
fn limited(budget: Option<u32>, term_ms: Option<u64>) -> Grant {
    Grant {
        delivery_budget: budget,
        term: term_ms.map(Duration::from_millis),
        ..full()
    }
}

/// What the broker counts for the client: its results that reported input since admission.
fn spent_by(broker: &Broker, conn: &BrokerConnection) -> Option<u64> {
    broker
        .retained()
        .expect("the broker is available")
        .spent
        .get(&conn.client())
        .copied()
}

/// A `type` into the input field of `page`.
fn type_into(page: &Value, request_id: &str, live: bool) -> Value {
    let mut arguments = target(page, "input", request_id, live);
    arguments["action"] = json!("type");
    arguments["text"] = json!("hello");
    arguments
}

/// Observes, then clicks the button live under a new request identifier.
fn observe_and_click(conn: &mut BrokerConnection, request_id: &str) -> Value {
    let page = observe(conn);
    act(conn, click(&page, request_id, true))
}

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

#[test]
fn it_37_a_budget_of_two_is_spent_by_two_deliveries_and_a_third_live_action_is_refused_naming_it() {
    let rig = rig();
    // A grant handed in by the caller is limited as one read from the store is.
    let mut conn = rig.connect(Some(limited(Some(2), None)));
    let page = observe(&mut conn);
    let first = click(&page, "b1", true);
    let first_result = act(&mut conn, first.clone());
    assert!(delivered(&first_result), "{first_result}");
    assert!(delivered(&observe_and_click(&mut conn, "b2")));
    assert_eq!(rig.world.events(), 2);
    assert_eq!(spent_by(&rig.broker, &conn), Some(2));

    let page = observe(&mut conn);
    let journaled = rig.engine_sizes()["journal_entries"];
    let third = act(&mut conn, click(&page, "b3", true));
    assert!(refused_for(&third, BUDGET_SPENT), "{third}");
    assert_no_screen_text(&third);
    assert_eq!(rig.world.events(), 2, "nothing reached the desktop");
    assert_eq!(
        rig.engine_sizes()["journal_entries"],
        journaled,
        "the refusal is not journaled"
    );
    // The same request again is new to the journal, so it is refused again.
    assert!(refused_for(
        &act(&mut conn, click(&page, "b3", true)),
        BUDGET_SPENT
    ));

    // A replay of a delivered request is answered after the spend, and spends nothing.
    assert_eq!(act(&mut conn, first.clone()), first_result);
    // Other arguments under a known identifier: REQUEST_CONFLICT, nothing spent.
    let conflict = act(&mut conn, target(&page, "input", "b1", true));
    assert_eq!(code(&conflict), Some("REQUEST_CONFLICT"), "{conflict}");
    // A dry run is still judged by the gate.
    assert_eq!(
        act(&mut conn, click(&page, "b4", false))["status"],
        "simulated"
    );
    assert_eq!(rig.world.events(), 2);
    assert_eq!(spent_by(&rig.broker, &conn), Some(2));
}

#[test]
fn it_37_an_engine_refusal_spends_nothing_and_an_indeterminate_result_spends_one() {
    let rig = rig();
    let mut conn = rig.connect(Some(limited(Some(1), None)));
    let old = observe(&mut conn);
    let _new = observe(&mut conn);
    let stale = act(&mut conn, click(&old, "s1", true));
    assert_eq!(code(&stale), Some("STALE_SNAPSHOT"), "{stale}");
    assert_eq!(spent_by(&rig.broker, &conn), Some(0));

    // The fixture reports fewer inserted events than were submitted: indeterminate, delivered=false.
    rig.world.short.store(true, Ordering::SeqCst);
    let uncertain = observe_and_click(&mut conn, "s2");
    assert_eq!(uncertain["status"], "indeterminate", "{uncertain}");
    assert_eq!(uncertain["input_delivered"], false);
    assert_eq!(spent_by(&rig.broker, &conn), Some(1));
    assert_eq!(rig.world.events(), 1, "handed to the desktop once");
    assert!(refused_for(
        &observe_and_click(&mut conn, "s3"),
        BUDGET_SPENT
    ));
    assert_eq!(rig.world.events(), 1);
}

#[test]
fn it_37_a_two_phase_type_spends_one_whether_its_keys_were_sent_or_only_its_click() {
    // Focus confirmed at the first read: click and keys. Never confirmed: the click alone.
    for (focus_from, keys) in [(0, 1), (usize::MAX, 0)] {
        let world = World::phased(focus_from);
        let broker = world.broker(McpConfig::default(), 8);
        let mut conn = broker.connect(Some(limited(Some(1), None))).unwrap();
        let page = observe(&mut conn);
        let typed = act(&mut conn, type_into(&page, "t1", true));
        assert_eq!(typed["input_delivered"], true, "{typed}");
        if keys == 0 {
            assert_eq!(typed["status"], "indeterminate", "{typed}");
        }
        assert_eq!(world.phases().keys.load(Ordering::SeqCst), keys, "{typed}");
        assert_eq!(world.events(), 1, "one focusing click");
        assert_eq!(spent_by(&broker, &conn), Some(1), "one action, one spend");
        let next = observe(&mut conn);
        assert!(refused_for(
            &act(&mut conn, type_into(&next, "t2", true)),
            BUDGET_SPENT
        ));
        assert_eq!(world.events(), 1);
        assert_eq!(world.phases().keys.load(Ordering::SeqCst), keys);
    }
}

#[test]
fn it_37_a_budget_of_zero_refuses_the_first_live_action_and_a_spent_budget_keeps_the_values() {
    let rig = rig();
    let mut zero = rig.connect(Some(limited(Some(0), None)));
    let page = see(&mut zero);
    assert_eq!(
        value_of(&page),
        Some(FIELD_VALUE),
        "observe only, with values"
    );
    assert!(refused_for(
        &act(&mut zero, click(&page, "z1", true)),
        BUDGET_SPENT
    ));
    assert_eq!(rig.world.events(), 0);
    drop(zero);

    let mut one = rig.connect(Some(limited(Some(1), None)));
    assert!(delivered(&observe_and_click(&mut one, "o1")));
    let page = see(&mut one);
    assert_eq!(
        value_of(&page),
        Some(FIELD_VALUE),
        "a spent budget keeps the values"
    );
    // Without values in the grant, a spent budget shows none either.
    drop(one);
    let mut blind_one = rig.connect(Some(Grant {
        delivery_budget: Some(1),
        ..blind()
    }));
    assert!(delivered(&observe_and_click(&mut blind_one, "o2")));
    assert_eq!(value_of(&see(&mut blind_one)), None);
}

/// A broker with an in-memory grant store and one client admitted with ticket 1 under grant.
fn ticketed(grant: Grant) -> (World, Arc<Grants>, Broker, BrokerConnection) {
    let world = World::new();
    let grants = Arc::new(Grants::default());
    let broker = world.ticket_broker(grants.clone(), 8);
    grants.set(&ticket(1), Some(grant));
    let conn = broker.admit(ticket(1).into_bytes()).unwrap();
    (world, grants, broker, conn)
}

#[test]
fn it_37_a_lowered_budget_counts_what_was_spent_and_a_raise_is_ignored() {
    let (world, grants, broker, mut conn) = ticketed(limited(Some(4), None));
    assert!(delivered(&observe_and_click(&mut conn, "l1")));
    assert!(delivered(&observe_and_click(&mut conn, "l2")));
    // Lowered to what was already spent: the next live action is refused at once.
    grants.set(&ticket(1), Some(limited(Some(2), None)));
    assert!(refused_for(
        &observe_and_click(&mut conn, "l3"),
        BUDGET_SPENT
    ));
    // Raised again: ignored for this client.
    grants.set(&ticket(1), Some(limited(Some(10), None)));
    assert!(refused_for(
        &observe_and_click(&mut conn, "l4"),
        BUDGET_SPENT
    ));
    grants.set(&ticket(1), Some(limited(None, None)));
    assert!(refused_for(
        &observe_and_click(&mut conn, "l5"),
        BUDGET_SPENT
    ));
    assert_eq!(world.events(), 2);
    assert_eq!(spent_by(&broker, &conn), Some(2));
}

#[test]
fn it_37_ten_then_five_then_eight_keeps_five() {
    let (world, grants, broker, mut conn) = ticketed(limited(Some(10), None));
    metrics(&mut conn);
    grants.set(&ticket(1), Some(limited(Some(5), None)));
    metrics(&mut conn);
    grants.set(&ticket(1), Some(limited(Some(8), None)));
    for n in 0..8 {
        let result = observe_and_click(&mut conn, &format!("k{n}"));
        if n < 5 {
            assert!(delivered(&result), "delivery {n}: {result}");
        } else {
            assert!(refused_for(&result, BUDGET_SPENT), "attempt {n}: {result}");
        }
    }
    assert_eq!(world.events(), 5);
    assert_eq!(spent_by(&broker, &conn), Some(5));
}

#[test]
fn it_37_withdrawing_and_relisting_with_a_higher_budget_keeps_the_count_and_ceiling() {
    let (world, grants, broker, mut conn) = ticketed(limited(Some(2), None));
    assert!(delivered(&observe_and_click(&mut conn, "w1")));
    // This client holds the lease and has deliveries left. With its grant withdrawn, the gate refuses it.
    grants.set(&ticket(1), None);
    let withdrawn = observe_and_click(&mut conn, "w2");
    assert_eq!(code(&withdrawn), Some("POLICY_DENIED"), "{withdrawn}");
    assert!(!refused_by_the_broker(&withdrawn), "{withdrawn}");
    assert_eq!(spent_by(&broker, &conn), Some(1));
    // Listed again with a larger budget: the ceiling of 2 stands, and the count of 1.
    grants.set(&ticket(1), Some(limited(Some(5), None)));
    assert!(delivered(&observe_and_click(&mut conn, "w3")));
    assert!(refused_for(
        &observe_and_click(&mut conn, "w4"),
        BUDGET_SPENT
    ));
    assert_eq!(world.events(), 2);
}

#[test]
fn it_37_a_purge_leaves_a_connected_clients_count_and_another_clients_leaving_too() {
    let (world, grants, broker, mut conn) = ticketed(limited(Some(2), None));
    assert!(delivered(&observe_and_click(&mut conn, "p1")));
    // This request honors the operator's purge. The ledger count is still one.
    world.operator.request_purge();
    let page = observe(&mut conn);
    assert!(!world.operator.purge_pending(), "the purge was honoured");
    assert_eq!(spent_by(&broker, &conn), Some(1));
    // A second client comes and goes. The first client's count remains one.
    grants.set(&ticket(2), Some(full()));
    let other = broker.admit(ticket(2).into_bytes()).unwrap();
    other.close();
    assert_eq!(spent_by(&broker, &conn), Some(1));
    assert!(delivered(&act(&mut conn, click(&page, "p2", true))));
    assert!(refused_for(
        &observe_and_click(&mut conn, "p3"),
        BUDGET_SPENT
    ));
    assert_eq!(world.events(), 2);
}

#[test]
fn it_37_a_new_ticket_starts_at_zero_a_restart_admits_a_listed_ticket_with_a_full_budget_and_leaving_deletes_the_ledger()
 {
    let (world, grants, broker, mut conn) = ticketed(limited(Some(1), None));
    assert!(delivered(&observe_and_click(&mut conn, "n1")));
    assert!(refused_for(
        &observe_and_click(&mut conn, "n2"),
        BUDGET_SPENT
    ));
    let first = conn.client();
    conn.close();
    let retained = broker.retained().unwrap();
    assert!(!retained.clients.contains(&first));
    assert!(
        !retained.spent.contains_key(&first),
        "leaving deletes the ledger"
    );

    // A new ticket for the same grant is a new client with a new ledger.
    grants.set(&ticket(2), Some(limited(Some(1), None)));
    let mut second = broker.admit(ticket(2).into_bytes()).unwrap();
    assert_eq!(spent_by(&broker, &second), Some(0));
    assert!(delivered(&observe_and_click(&mut second, "n3")));
    second.close();

    // A fresh broker using the same in-memory store admits the first ticket with a fresh budget.
    let restarted = world.ticket_broker(grants.clone(), 8);
    let mut again = restarted.admit(ticket(1).into_bytes()).unwrap();
    assert_eq!(spent_by(&restarted, &again), Some(0));
    assert!(delivered(&observe_and_click(&mut again, "n4")));
    assert!(refused_for(
        &observe_and_click(&mut again, "n5"),
        BUDGET_SPENT
    ));
    assert_eq!(world.events(), 3);
}

#[test]
fn it_37_a_sole_client_with_the_same_policy_and_a_budget_matches_stdio_in_the_fixture_until_refusal()
 {
    let policy = live_policy();
    let equal_with_budget = Grant {
        applications: policy.allowed_applications.iter().cloned().collect(),
        deliver_input: policy.actuation_enabled,
        read_values: policy.include_values,
        delivery_budget: Some(2),
        ..Grant::default()
    };
    let mut twin = Twin::with_grant(McpConfig::default(), true, equal_with_budget);
    twin.request("server/discover", json!({}));
    twin.request("tools/list", json!({}));
    let page = twin.structured("observe_screen", json!({ "include_values": true }));
    assert_eq!(
        twin.structured("execute_action", click(&page, "d0", false))["status"],
        "simulated"
    );
    assert!(delivered(
        &twin.structured("execute_action", click(&page, "d1", true))
    ));
    let page = twin.structured("observe_screen", json!({}));
    assert!(delivered(
        &twin.structured("execute_action", click(&page, "d2", true))
    ));
    twin.structured("execute_action", click(&page, "d1", true));
    let page = twin.structured("observe_screen", json!({}));
    assert!(twin.compared >= 8);
    // On the next new live request, the stdio fixture delivers and the broker refuses for the budget.
    let message = json!({ "jsonrpc": "2.0", "id": 99, "method": "tools/call",
        "params": { "_meta": modern_meta(), "name": "execute_action",
                    "arguments": click(&page, "d3", true) } })
    .to_string();
    let stdio: Value =
        serde_json::from_str(&twin.stdio.handle_message(message.as_bytes()).unwrap()).unwrap();
    let broker: Value = serde_json::from_str(
        &twin
            .broker
            .connection()
            .handle_message(message.as_bytes())
            .unwrap(),
    )
    .unwrap();
    assert!(delivered(&stdio["result"]["structuredContent"]));
    assert!(refused_for(
        &broker["result"]["structuredContent"],
        BUDGET_SPENT
    ));
}

#[test]
fn it_38_an_action_one_millisecond_before_the_end_is_delivered_and_one_at_the_end_is_refused() {
    let rig = rig();
    let mut conn = rig.connect(Some(limited(None, Some(1_000))));
    rig.world.advance(ms(999));
    assert!(delivered(&observe_and_click(&mut conn, "e1")));
    rig.world.advance(ms(1));
    let page = see(&mut conn);
    let refused = act(&mut conn, click(&page, "e2", true));
    assert!(refused_for(&refused, TERM_ENDED), "{refused}");
    assert_no_screen_text(&refused);
    assert_eq!(rig.world.events(), 1);
    assert_eq!(spent_by(&rig.broker, &conn), Some(1));
}

#[test]
fn it_38_after_the_end_the_page_has_no_values_and_dry_runs_replays_and_metrics_are_answered() {
    let rig = rig();
    let mut conn = rig.connect(Some(limited(None, Some(1_000))));
    let page = see(&mut conn);
    assert_eq!(value_of(&page), Some(FIELD_VALUE));
    let first = click(&page, "a1", true);
    let first_result = act(&mut conn, first.clone());
    assert!(delivered(&first_result));
    rig.world.advance(ms(1_000));
    let page = see(&mut conn);
    assert_eq!(
        value_of(&page),
        None,
        "served under the default grant although read_values is true"
    );
    assert_eq!(
        act(&mut conn, click(&page, "a2", false))["status"],
        "simulated"
    );
    assert_eq!(act(&mut conn, first), first_result, "a replay");
    assert_eq!(metrics(&mut conn)["delivered_actions"], 1);
    assert!(refused_for(
        &act(&mut conn, click(&page, "a3", true)),
        TERM_ENDED
    ));
    assert_eq!(rig.world.events(), 1);
}

#[test]
fn it_38_the_term_runs_while_the_client_waits_for_the_lease() {
    let rig = rig();
    let mut holder = rig.connect(Some(full()));
    let mut waiter = rig.connect(Some(limited(None, Some(1_000))));
    holder.acquire().expect("the first client holds the lease");
    assert_eq!(waiter.acquire(), Ok(Acquired::Queued { position: 1 }));
    rig.world.advance(ms(1_500));
    observe(&mut holder);
    holder.release().expect("the holder releases");
    // The lease passed to the waiter after its term ended: its live action is refused for the
    // term, while `_meta` says it holds the lease.
    let page = observe(&mut waiter);
    let whole = act_result(&mut waiter, click(&page, "q1", true));
    assert!(
        refused_for(&whole["structuredContent"], TERM_ENDED),
        "{whole}"
    );
    assert_eq!(
        lease_of(&whole).map(|lease| lease["state"].clone()),
        Some(json!("holder")),
        "{whole}"
    );
    assert_eq!(rig.world.events(), 0);
}

#[test]
fn it_38_the_term_starts_at_admission_not_at_the_first_grant_read() {
    let world = World::new();
    let grants = Arc::new(Grants::default());
    let broker = world.ticket_broker(grants.clone(), 8);
    // Admitted while the store lists nothing for its ticket (an invalid file reads the same).
    let mut conn = broker.admit(ticket(1).into_bytes()).unwrap();
    let page = observe(&mut conn);
    assert_eq!(
        code(&act(&mut conn, click(&page, "f1", true))),
        Some("POLICY_DENIED")
    );
    world.advance(ms(1_500));
    // Listed only after its term would have ended, counted from admission.
    grants.set(&ticket(1), Some(limited(None, Some(1_000))));
    let refused = observe_and_click(&mut conn, "f2");
    assert!(refused_for(&refused, TERM_ENDED), "{refused}");
    assert_eq!(world.events(), 0);
}

#[test]
fn it_38_a_two_phase_type_admitted_before_the_end_sends_keys_and_later_live_input_is_refused() {
    // The fixture reports focus on the fourth read. The clock is past the term after the action.
    let world = World::phased(3);
    let broker = world.broker(McpConfig::default(), 8);
    let mut conn = broker.connect(Some(limited(None, Some(1_000)))).unwrap();
    world.advance(ms(990));
    let page = observe(&mut conn);
    assert!(
        world.clock.now() < ms(1_000),
        "the manual clock must be before the term at the action call"
    );
    let typed = act(&mut conn, type_into(&page, "p1", true));
    assert_eq!(typed["input_delivered"], true, "{typed}");
    assert_eq!(world.phases().keys.load(Ordering::SeqCst), 1, "{typed}");
    assert!(
        world.clock.now() > ms(1_000),
        "the manual clock was past the term after the action: {:?}",
        world.clock.now()
    );
    let next = observe(&mut conn);
    assert!(refused_for(
        &act(&mut conn, type_into(&next, "p2", true)),
        TERM_ENDED
    ));
    assert_eq!(world.phases().keys.load(Ordering::SeqCst), 1);
}

#[test]
fn it_38_a_term_of_zero_is_served_as_no_grant() {
    let (world, _grants, _broker, mut conn) = ticketed(limited(None, Some(0)));
    let page = see(&mut conn);
    assert_eq!(value_of(&page), None);
    assert_eq!(
        act(&mut conn, click(&page, "z1", false))["status"],
        "simulated"
    );
    assert!(refused_for(
        &act(&mut conn, click(&page, "z2", true)),
        TERM_ENDED
    ));
    assert_eq!(world.events(), 0);
}

#[test]
fn it_38_a_lowered_term_refuses_the_next_live_action_and_a_raise_does_not_restore_it() {
    let (world, grants, _broker, mut conn) = ticketed(limited(None, Some(5_000)));
    world.advance(ms(1_000));
    assert!(delivered(&observe_and_click(&mut conn, "t1")));
    grants.set(&ticket(1), Some(limited(None, Some(1_000))));
    assert!(refused_for(&observe_and_click(&mut conn, "t2"), TERM_ENDED));
    grants.set(&ticket(1), Some(limited(None, Some(10_000))));
    assert!(refused_for(&observe_and_click(&mut conn, "t3"), TERM_ENDED));
    assert_eq!(world.events(), 1);
}

#[test]
fn it_38_a_term_that_cannot_be_added_to_the_admission_is_an_ended_term() {
    let rig = rig();
    // A page from a client without limits, then the clock at its largest instant.
    let mut first = rig.connect(Some(full()));
    let page = observe(&mut first);
    rig.world.advance(Duration::MAX);
    let mut late = rig.connect(Some(limited(None, Some(1))));
    let refused = act(&mut late, click(&page, "m1", true));
    assert!(refused_for(&refused, TERM_ENDED), "{refused}");
    assert_eq!(rig.world.events(), 0);
}

// ---- IT-14: a grant's window classes and pin, refused at the gate ----

#[test]
fn it_14_a_grant_whose_window_class_or_pin_the_window_does_not_match_is_refused_at_the_gate() {
    let refusals = [
        (
            "class",
            Grant {
                window_classes: BTreeMap::from([(
                    APP.to_owned(),
                    BTreeSet::from(["Other".to_owned()]),
                )]),
                ..full()
            },
            "class",
        ),
        (
            "pin",
            Grant {
                window_pin: Some(WindowPin::Window(2)),
                ..full()
            },
            "pins",
        ),
    ];
    for (what, grant, says) in refusals {
        let rig = rig();
        let mut conn = rig.connect(Some(grant));
        let refused = observe_and_click(&mut conn, "w1");
        assert_eq!(code(&refused), Some("POLICY_DENIED"), "{what}: {refused}");
        assert!(
            !refused_by_the_broker(&refused),
            "{what}: the gate's refusal"
        );
        let message = refused["error"]["message"].as_str().unwrap();
        assert!(message.contains(says), "{what}: {message}");
        assert_no_screen_text(&refused);
        assert_eq!(rig.world.events(), 0, "{what}");
    }
    // The fixture attests this class and handle. Each matching limit is a separate positive control.
    let controls = [
        Grant {
            window_classes: BTreeMap::from([(
                APP.to_owned(),
                BTreeSet::from(["FixtureWindow".to_owned()]),
            )]),
            ..full()
        },
        Grant {
            window_pin: Some(WindowPin::Window(1)),
            ..full()
        },
    ];
    for grant in controls {
        let rig = rig();
        let mut conn = rig.connect(Some(grant.clone()));
        assert!(
            delivered(&observe_and_click(&mut conn, "w2")),
            "{grant:?} delivers"
        );
        assert_eq!(rig.world.events(), 1);
    }
}

// ---- IT-39: generated interleavings with budgets and terms, and real threads ----

/// One client's limits as the test predicts them, independently of the broker's ledger.
struct Account {
    admitted_at: Duration,
    spent: u64,
    budget: Option<u32>,
    term: Option<Duration>,
}

impl Account {
    fn new(admitted_at: Duration) -> Self {
        Self {
            admitted_at,
            spent: 0,
            budget: None,
            term: None,
        }
    }

    /// The grant read at a call: each ceiling the smaller of what it was and what is read.
    /// Returns whether a ceiling went down.
    fn read(&mut self, grant: &Grant) -> bool {
        let budget = match (self.budget, grant.delivery_budget) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, None) => a,
            (None, b) => b,
        };
        let term = match (self.term, grant.term) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, None) => a,
            (None, b) => b,
        };
        let lowered = (self.budget.is_some() && budget != self.budget)
            || (self.term.is_some() && term != self.term);
        self.budget = budget;
        self.term = term;
        lowered
    }

    /// The instant the term ends, `None` without a term; an overflow ends it at admission.
    fn end(&self) -> Option<Duration> {
        self.term.map(|term| {
            self.admitted_at
                .checked_add(term)
                .unwrap_or(self.admitted_at)
        })
    }

    fn term_ended(&self, now: Duration) -> bool {
        self.end().is_some_and(|end| end <= now)
    }

    fn budget_spent(&self) -> bool {
        self.budget.is_some_and(|b| self.spent >= u64::from(b))
    }
}

/// A limited client of the generated run.
struct Limited {
    conn: BrokerConnection,
    account: Account,
    /// The ticket it attached with, or the grant it was handed.
    ticket: Option<String>,
    handed: Option<Grant>,
    page: Option<Value>,
    /// The latest requests the engine answered for it (so its journal holds them): arguments
    /// and the result. Kept short, far below the journal's share, so none is forgotten.
    recent: Vec<(Value, Value)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum LimitSeen {
    Delivered,
    BudgetSpent,
    TermEnded,
    ReplayAfterSpend,
    LoweredByEdit,
    Conflict,
    DryRun,
    Other,
}

/// The one footer of a generated run (IT-39, IT-42). The run calls [`Footer::check`] once for
/// every numbered step, the early paths (an admission, an action with no page) included, and
/// asserts at the end that `checked` equals its number of steps.
#[derive(Default)]
struct Footer {
    /// The steps checked so far.
    checked: usize,
    /// The desktop's handed actions already examined.
    handed: usize,
}

impl Footer {
    /// Compares the broker with the model after step `step`: the connected clients and the keys
    /// of `spent` are the clients of `counts`, each count is the modeled one, the effective
    /// policy equals the operator's between calls, the desktop's handoffs equal `reported`, the
    /// modeled total of new results that reported input, and every action handed to the desktop
    /// during this step has a kind `allowed` admits.
    fn check(
        &mut self,
        step: usize,
        world: &World,
        broker: &Broker,
        counts: &[(ClientId, u64)],
        reported: usize,
        allowed: &dyn Fn(ActionKindName) -> bool,
    ) {
        self.checked += 1;
        let retained = broker.retained().unwrap();
        let mut connected = BTreeSet::new();
        for (client, spent) in counts {
            connected.insert(*client);
            assert_eq!(
                retained.spent.get(client),
                Some(spent),
                "step {step}: the count of {client:?}"
            );
        }
        assert_eq!(retained.clients, connected, "step {step}");
        assert_eq!(
            retained.spent.keys().copied().collect::<BTreeSet<_>>(),
            connected
        );
        assert!(
            !retained.grant_installed,
            "step {step}: the effective policy differs from the operator's between calls"
        );
        assert_eq!(
            world.events(),
            reported,
            "step {step}: desktop handoffs differ from the modeled total"
        );
        let handed = world.desktop.handed_actions();
        for action in &handed[self.handed..] {
            let kind = action.kind().name();
            assert!(
                allowed(kind),
                "step {step}: a {kind:?} was handed to the desktop outside the acting client's kinds ceiling"
            );
        }
        self.handed = handed.len();
    }
}

fn random_limits(rng: &mut Rng) -> (Option<u32>, Option<u64>) {
    let budget = match rng.below(6) {
        0 | 1 => None,
        2 => Some(0),
        n => Some(u32::try_from(n - 2).unwrap()),
    };
    let term = match rng.below(6) {
        0 | 1 => None,
        2 => Some(0),
        _ => Some(u64::try_from(2_000 + rng.below(20_000)).unwrap()),
    };
    (budget, term)
}

#[test]
#[allow(clippy::too_many_lines)] // one generated run: each kind of step beside its prediction
fn it_39_generated_steps_match_the_ledger_and_new_input_respects_entry_limits() {
    const STEPS: usize = 4_000;
    const SLOTS: usize = 4;
    let world = World::new();
    let grants = Arc::new(Grants::default());
    let broker = world.ticket_broker(grants.clone(), SLOTS);
    let mut rng = Rng(0x0040_D139);
    let mut slots: Vec<Option<Limited>> = (0..SLOTS).map(|_| None).collect();
    let (mut issued, mut next_request) = (0_u64, 0_u64);
    let mut seen: BTreeMap<LimitSeen, usize> = BTreeMap::new();
    let mut reported = 0_usize;
    let mut footer = Footer::default();

    for step in 0..STEPS {
        let now = world.clock.now();
        let index = rng.below(SLOTS);
        let dice = rng.below(100);
        'step: {
            let Some(slot) = slots[index].as_mut() else {
                // Admit a client, by ticket or by hand, with random limits.
                let (budget, term_ms) = random_limits(&mut rng);
                let grant = limited(budget, term_ms);
                let (conn, ticket, handed) = if rng.chance(50) {
                    issued += 1;
                    let presented = ticket(issued);
                    grants.set(&presented, Some(grant));
                    let conn = broker.admit(presented.clone().into_bytes()).unwrap();
                    (conn, Some(presented), None)
                } else {
                    (
                        broker.connect(Some(grant.clone())).unwrap(),
                        None,
                        Some(grant),
                    )
                };
                slots[index] = Some(Limited {
                    conn,
                    account: Account::new(now),
                    ticket,
                    handed,
                    page: None,
                    recent: Vec::new(),
                });
                break 'step;
            };
            // The grant this call will read: the store's, or the one handed in.
            let reads = |slot: &Limited| match &slot.ticket {
                Some(presented) => grants.listed().get(&sha256(presented)).cloned(),
                None => slot.handed.clone(),
            };
            match dice {
                // Leave.
                0..=3 => {
                    let slot = slots[index].take().unwrap();
                    let client = slot.conn.client();
                    slot.conn.close();
                    let retained = broker.retained().unwrap();
                    assert!(!retained.spent.contains_key(&client), "step {step}");
                }
                // Edit the in-memory grant store: lower, raise, withdraw or list the grant again.
                4..=13 => {
                    if let Some(presented) = &slot.ticket {
                        let edit = if rng.chance(15) {
                            None
                        } else {
                            let (budget, term_ms) = random_limits(&mut rng);
                            Some(limited(budget, term_ms))
                        };
                        grants.set(presented, edit);
                    }
                }
                // Time passes.
                14..=23 => world.advance(ms(u64::try_from(100 + rng.below(1_400)).unwrap())),
                // The lease, through the methods (no tool call: the store is not asked).
                24..=33 => {
                    if rng.chance(60) {
                        let _ = slot.conn.acquire();
                    } else {
                        let _ = slot.conn.release();
                    }
                }
                // The operator's purge: perception state goes, every count stays. It is honoured at
                // the next request and forgets every journal, so nothing before it is retried.
                34..=35 => {
                    world.operator.request_purge();
                    for slot in slots.iter_mut().flatten() {
                        slot.recent.clear();
                    }
                }
                // Observe.
                36..=55 => {
                    if let Some(grant) = reads(slot)
                        && slot.account.read(&grant)
                    {
                        *seen.entry(LimitSeen::LoweredByEdit).or_default() += 1;
                    }
                    let page = observe(&mut slot.conn);
                    assert!(!world.operator.purge_pending(), "step {step}: honoured");
                    if page["elements"].is_array() {
                        slot.page = Some(page);
                    }
                }
                // Act: a new request (live or dry), a retry or a conflict.
                _ => {
                    let retry = dice >= 90 && !slot.recent.is_empty();
                    let conflict = !retry && dice >= 86 && !slot.recent.is_empty();
                    let (arguments, known) = if retry || conflict {
                        let (arguments, result) = slot.recent[rng.below(slot.recent.len())].clone();
                        if conflict {
                            let mut other = arguments.clone();
                            other["dry_run"] = json!(arguments["dry_run"] != true);
                            (other, Some((arguments, result)))
                        } else {
                            (arguments, Some((Value::Null, result)))
                        }
                    } else {
                        let Some(page) = &slot.page else { break 'step };
                        next_request += 1;
                        let live = rng.chance(80);
                        (click(page, &format!("g{next_request}"), live), None)
                    };
                    // The grant this call reads, as the broker reads it at the call's entry.
                    if reads(slot).is_some_and(|grant| slot.account.read(&grant)) {
                        *seen.entry(LimitSeen::LoweredByEdit).or_default() += 1;
                    }
                    let live = arguments["dry_run"] == false;
                    let response = act(&mut slot.conn, arguments.clone());
                    assert_no_screen_text(&response);
                    let outcome = match &known {
                        Some((_, stored)) if !conflict => {
                            assert_eq!(&response, stored, "step {step}: a retry replays");
                            if slot.account.budget_spent() {
                                LimitSeen::ReplayAfterSpend
                            } else {
                                LimitSeen::Other
                            }
                        }
                        Some(_) => {
                            assert_eq!(code(&response), Some("REQUEST_CONFLICT"), "step {step}");
                            LimitSeen::Conflict
                        }
                        None if !live => {
                            assert!(!refused_by_the_broker(&response), "step {step}");
                            LimitSeen::DryRun
                        }
                        None if slot.account.term_ended(now) => {
                            assert!(
                                refused_for(&response, TERM_ENDED),
                                "step {step}: {response}"
                            );
                            LimitSeen::TermEnded
                        }
                        None if slot.account.budget_spent() => {
                            assert!(
                                refused_for(&response, BUDGET_SPENT),
                                "step {step}: {response}"
                            );
                            LimitSeen::BudgetSpent
                        }
                        None => {
                            assert!(
                                !refused_for(&response, TERM_ENDED)
                                    && !refused_for(&response, BUDGET_SPENT),
                                "step {step}: {response}"
                            );
                            if delivered(&response) || response["status"] == "indeterminate" {
                                // A new result that reports input must fit the budget in force at this call's entry.
                                assert!(
                                slot.account
                                    .budget
                                    .is_none_or(|budget| slot.account.spent < u64::from(budget)),
                                "step {step}: new input exceeded the budget ceiling at entry"
                            );
                                assert!(
                                    slot.account.end().is_none_or(|end| now < end),
                                    "step {step}: new input was reported for a call at or after the term's end"
                                );
                                slot.account.spent += 1;
                                reported += 1;
                                LimitSeen::Delivered
                            } else {
                                LimitSeen::Other
                            }
                        }
                    };
                    // What the engine answered is in the client's journal; the broker's refusals
                    // are not.
                    if known.is_none() && !refused_by_the_broker(&response) {
                        slot.recent.push((arguments, response));
                        if slot.recent.len() > 8 {
                            slot.recent.remove(0);
                        }
                    }
                    *seen.entry(outcome).or_default() += 1;
                }
            }
        }
        // After every step, compare connected clients, ledger counts and desktop handoffs with the model.
        let counts: Vec<(ClientId, u64)> = slots
            .iter()
            .flatten()
            .map(|slot| (slot.conn.client(), slot.account.spent))
            .collect();
        footer.check(step, &world, &broker, &counts, reported, &|_| true);
    }
    assert_eq!(
        footer.checked, STEPS,
        "the generated run did not check every step"
    );
    for outcome in [
        LimitSeen::Delivered,
        LimitSeen::BudgetSpent,
        LimitSeen::TermEnded,
        LimitSeen::ReplayAfterSpend,
        LimitSeen::LoweredByEdit,
        LimitSeen::Conflict,
        LimitSeen::DryRun,
    ] {
        assert!(
            seen.get(&outcome).copied().unwrap_or(0) > 0,
            "{outcome:?} never occurred: {seen:?}"
        );
    }
}

/// Four real clients with a budget of one each race for the lease and the desktop.
///
/// Why two actions of **one** client cannot race here, and are not tested for it: a connection's
/// calls are sequential (each message is answered before the next is read), and every call of
/// every client holds the broker's one lock from the read of its grant through the check, the
/// engine call and the count (ADR-0040, proposed; G1). What can race is several clients, which
/// is what this test drives.
#[test]
fn it_39_four_threads_with_a_budget_of_one_each_deliver_exactly_four_times() {
    behind_the_watchdog(four_threads_with_a_budget_of_one_each);
}

/// Runs a threaded grant case (IT-39, IT-42) behind an outer wall-clock watchdog that can only
/// fail the test: `case` builds, runs and drops its whole fixture on a worker the harness owns
/// and never joins, and it is given the deadline its own loops check.
fn behind_the_watchdog(case: fn(std::time::Instant)) {
    /// Wall-clock allowance for the whole case, including its cleanup.
    const DEADLINE: std::time::Duration = std::time::Duration::from_secs(120);
    // Use one wall-clock deadline for the whole case, including its worker joins and cleanup.
    // The broker still uses the injected manual clock.
    // Dropping the outer handle detaches the case, so a blocked worker cannot hold the harness.
    let deadline = std::time::Instant::now() + DEADLINE;
    let (done, outcome) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let result = catch_unwind(AssertUnwindSafe(|| {
            case(deadline);
        }));
        let _ = done.send(result);
    });
    let received =
        outcome.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()));
    let in_time = std::time::Instant::now() < deadline;
    drop(worker);
    match received {
        Ok(_) if !in_time => panic!("the threaded grant case did not complete by its deadline"),
        Ok(Ok(())) => {}
        Ok(Err(panic)) => std::panic::resume_unwind(panic),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            panic!("the threaded grant case did not complete by its deadline")
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            panic!("the threaded grant case ended without reporting its result")
        }
    }
}

/// The whole threaded case of IT-39: the world, the broker, the four connections, the scoped
/// threads, the barrier, every broker call, the joins, the checks and the cleanup.
fn four_threads_with_a_budget_of_one_each(deadline: std::time::Instant) {
    /// The turns as the lease's holder each thread takes: one delivery, then refusals.
    const ROUNDS: usize = 10;
    const CLIENTS: usize = 4;
    let world = World::new();
    let broker = world.broker(McpConfig::default(), CLIENTS);
    let connections: Vec<BrokerConnection> = (0..CLIENTS)
        .map(|_| broker.connect(Some(limited(Some(1), None))).unwrap())
        .collect();
    let barrier = std::sync::Barrier::new(CLIENTS);

    let results: Vec<(BrokerConnection, Vec<Value>)> = std::thread::scope(|scope| {
        let handles: Vec<_> = connections
            .into_iter()
            .enumerate()
            .map(|(thread, mut conn)| {
                let barrier = &barrier;
                scope.spawn(move || {
                    barrier.wait();
                    let mut live = Vec::new();
                    // A round is one turn as holder. A waiter asks again without losing its place.
                    // The holder releases after each attempt. Check the recorded live outcomes after the joins.
                    while live.len() < ROUNDS {
                        assert!(
                            std::time::Instant::now() < deadline,
                            "thread {thread} ran out of time"
                        );
                        let _ = conn.acquire();
                        let whole = observe_with(&mut conn, json!({}));
                        let holds =
                            lease_of(&whole).is_some_and(|lease| lease["state"] == "holder");
                        if holds {
                            let page = whole["structuredContent"].clone();
                            let id = format!("h{thread}-{}", live.len());
                            let response = act(&mut conn, click(&page, &id, true));
                            assert_no_screen_text(&response);
                            live.push(response);
                            conn.release().expect("the holder releases");
                        } else {
                            std::thread::yield_now();
                        }
                    }
                    (conn, live)
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });

    let retained = broker.retained().unwrap();
    for (conn, live) in &results {
        let reported: Vec<&Value> = live
            .iter()
            .filter(|r| delivered(r) || r["status"] == "indeterminate")
            .collect();
        assert_eq!(
            reported.len(),
            1,
            "one result reporting input for {:?}: {live:?}",
            conn.client()
        );
        assert_eq!(retained.spent.get(&conn.client()), Some(&1));
        assert!(
            delivered(&live[0]),
            "the first live attempt must deliver: {live:?}"
        );
        assert!(
            live[1..].iter().all(|r| refused_for(r, BUDGET_SPENT)),
            "every live attempt after the first must be refused for the budget: {live:?}"
        );
    }
    assert_eq!(
        world.events(),
        CLIENTS,
        "exactly four actions reached the desktop"
    );
    for (conn, _) in results {
        conn.close();
    }
}

// ---- IT-40, IT-41, IT-42: the action kinds a grant allows (ADR-0040, proposed) ----

fn kind_set(kinds: &[ActionKindName]) -> BTreeSet<ActionKindName> {
    kinds.iter().copied().collect()
}

/// Everything the operator's policy allows, limited to `kinds`; `None` sets no kinds limit.
fn allowing(kinds: Option<&[ActionKindName]>) -> Grant {
    Grant {
        action_kinds: kinds.map(kind_set),
        ..full()
    }
}

/// A scroll of one step down over the button of `page`.
fn scroll_on(page: &Value, request_id: &str, live: bool) -> Value {
    let mut arguments = click(page, request_id, live);
    arguments["action"] = json!("scroll");
    arguments["direction"] = json!("down");
    arguments["steps"] = json!(1);
    arguments
}

/// A request of `kind` on `page`: a click or a scroll on the button, a `type` into the input.
fn of_kind(kind: ActionKindName, page: &Value, request_id: &str, live: bool) -> Value {
    match kind {
        ActionKindName::Click => click(page, request_id, live),
        ActionKindName::Type => type_into(page, request_id, live),
        ActionKindName::Scroll => scroll_on(page, request_id, live),
    }
}

/// The broker's refusal by kind: `POLICY_DENIED` with the kinds text, `rejected`, nothing
/// delivered.
fn refused_by_kind(structured: &Value) -> bool {
    refused_for(structured, KIND_NOT_GRANTED)
}

/// A result that reports input: delivered, or `indeterminate`.
fn reports_input(structured: &Value) -> bool {
    delivered(structured) || structured["status"] == "indeterminate"
}

/// The grant equal to the operator's policy of these tests, with `kinds`.
fn equal_to_policy_with(kinds: Option<&[ActionKindName]>) -> Grant {
    let policy = live_policy();
    Grant {
        applications: policy.allowed_applications.iter().cloned().collect(),
        deliver_input: policy.actuation_enabled,
        read_values: policy.include_values,
        action_kinds: kinds.map(kind_set),
        ..Grant::default()
    }
}

#[test]
fn it_40_click_only_refuses_live_and_dry_type_and_scroll_and_delivers_a_click_on_the_same_page() {
    // In this fixture an otherwise admissible live type can hand a focus click to the desktop and read focus.
    let world = World::phased(0);
    let broker = world.broker(McpConfig::default(), 8);
    let mut conn = broker
        .connect(Some(allowing(Some(&[ActionKindName::Click]))))
        .unwrap();
    let page = observe(&mut conn);
    let journaled = broker.retained().unwrap().engine["journal_entries"];
    let polls = world.phases().polls.load(Ordering::SeqCst);
    for arguments in [
        type_into(&page, "k1", true),
        type_into(&page, "k2", false),
        scroll_on(&page, "k3", false),
        scroll_on(&page, "k4", true),
    ] {
        let result = act(&mut conn, arguments.clone());
        assert!(refused_by_kind(&result), "{arguments}: {result}");
        assert_no_screen_text(&result);
    }
    assert_eq!(world.events(), 0, "no event, so no focusing click");
    assert_eq!(
        world.phases().polls.load(Ordering::SeqCst),
        polls,
        "no focus read"
    );
    assert_eq!(world.phases().keys.load(Ordering::SeqCst), 0, "no keys");
    assert_eq!(
        broker.retained().unwrap().engine["journal_entries"],
        journaled,
        "the journal entry count did not change"
    );
    assert_eq!(spent_by(&broker, &conn), Some(0));
    // Repeat the same arguments and check for the same kind refusal.
    assert!(refused_by_kind(&act(
        &mut conn,
        type_into(&page, "k1", true)
    )));
    // The live click on the same page still succeeds in this fixture.
    let clicked = act(&mut conn, click(&page, "k5", true));
    assert!(delivered(&clicked), "{clicked}");
    assert_eq!(world.events(), 1);
    assert_eq!(spent_by(&broker, &conn), Some(1));
}

#[test]
fn it_40_a_kind_refusal_carries_the_lease_report_of_a_refusal_for_want_of_the_lease() {
    let rig = rig();
    let mut holder = rig.connect(Some(full()));
    let mut other = rig.connect(Some(allowing(Some(&[ActionKindName::Click]))));
    holder.acquire().unwrap();
    let page = observe(&mut holder);
    let by_kind = act_result(&mut other, type_into(&page, "m1", true));
    let by_lease = act_result(&mut other, click(&page, "m2", true));
    assert!(refused_by_kind(&by_kind["structuredContent"]), "{by_kind}");
    assert!(
        refused_without_lease(&by_lease["structuredContent"]),
        "{by_lease}"
    );
    let kind_meta = lease_of(&by_kind);
    assert!(kind_meta.is_some(), "{by_kind}");
    assert_eq!(kind_meta, lease_of(&by_lease));
    assert_eq!(rig.world.events(), 0);
}

#[test]
fn it_40_an_empty_kinds_list_refuses_a_dry_run_click_and_no_limit_or_the_three_kinds_simulate_each_kind()
 {
    let rig = rig();
    let mut nothing = rig.connect(Some(allowing(Some(&[]))));
    let page = observe(&mut nothing);
    let dry = act(&mut nothing, click(&page, "e1", false));
    assert!(refused_by_kind(&dry), "{dry}");
    drop(nothing);
    for kinds in [None, Some(&ActionKindName::ALL[..])] {
        let mut conn = rig.connect(Some(allowing(kinds)));
        let page = observe(&mut conn);
        for kind in ActionKindName::ALL {
            let id = format!("s-{}", kind.as_str());
            let simulated = act(&mut conn, of_kind(kind, &page, &id, false));
            assert_eq!(
                simulated["status"], "simulated",
                "{kinds:?} {kind:?}: {simulated}"
            );
        }
        let live = act(&mut conn, click(&page, "live", true));
        assert!(delivered(&live), "{kinds:?}: {live}");
        drop(conn);
    }
    assert_eq!(rig.world.events(), 2);
}

#[test]
fn it_40_the_schemas_action_names_are_the_kind_names_and_each_parses_to_its_kind() {
    let schema: Value =
        serde_json::from_str(ommatix_adapter_mcp::schemas::EXECUTE_ACTION_INPUT).unwrap();
    let names: Vec<&str> = schema["properties"]["action"]["enum"]
        .as_array()
        .expect("the action enumeration")
        .iter()
        .map(|name| name.as_str().expect("a name"))
        .collect();
    assert_eq!(names, ActionKindName::ALL.map(ActionKindName::as_str));
    for name in names {
        let mut arguments = json!({
            "request_id": "r", "session_id": SESSION, "snapshot_id": "s1",
            "geometry_epoch": 1, "target_id": "e1", "expected_revision": 1, "action": name
        });
        match name {
            "type" => arguments["text"] = json!("x"),
            "scroll" => {
                arguments["direction"] = json!("down");
                arguments["steps"] = json!(1);
            }
            _ => {}
        }
        let request =
            ommatix_adapter_mcp::dto::parse_action_args(&arguments).expect("valid arguments");
        assert_eq!(request.action.name().as_str(), name);
    }
}

/// Dry runs of the three kinds on one page, then a live click, a live `type` and a live scroll,
/// each on a page observed for it, and the metrics.
fn kinds_session(twin: &mut Twin) {
    let page = twin.structured("observe_screen", json!({ "include_values": true }));
    for kind in ActionKindName::ALL {
        let id = format!("dry-{}", kind.as_str());
        let dry = twin.structured("execute_action", of_kind(kind, &page, &id, false));
        assert_eq!(dry["status"], "simulated", "{kind:?}: {dry}");
    }
    for kind in ActionKindName::ALL {
        let page = twin.structured("observe_screen", json!({}));
        let id = format!("live-{}", kind.as_str());
        twin.structured("execute_action", of_kind(kind, &page, &id, true));
    }
    twin.structured("get_engine_metrics", json!({}));
}

#[test]
fn it_19_a_sole_client_with_the_policys_grant_listing_the_three_kinds_gets_the_stdio_bytes_for_the_exercised_requests()
 {
    let all = Some(&ActionKindName::ALL[..]);
    let mut twin = Twin::with_grant(McpConfig::default(), true, equal_to_policy_with(all));
    twin.request("server/discover", json!({}));
    scripted_session(&mut twin);
    let before = twin.compared;
    kinds_session(&mut twin);
    assert_eq!(
        twin.compared,
        before + 11,
        "every kinds request was compared"
    );
}

#[test]
fn it_19_a_sole_client_with_the_policys_grant_and_only_click_gets_the_stdio_bytes_until_its_first_type()
 {
    let only_click = Some(&[ActionKindName::Click][..]);
    let mut twin = Twin::with_grant(McpConfig::default(), true, equal_to_policy_with(only_click));
    twin.request("server/discover", json!({}));
    twin.request("tools/list", json!({}));
    let page = twin.structured("observe_screen", json!({ "include_values": true }));
    assert_eq!(
        twin.structured("execute_action", click(&page, "c0", false))["status"],
        "simulated"
    );
    assert!(delivered(
        &twin.structured("execute_action", click(&page, "c1", true))
    ));
    let page = twin.structured("observe_screen", json!({}));
    assert_eq!(twin.compared, 6);
    // A dry-run type: the stdio server simulates it and the broker refuses it by kind.
    let message = json!({ "jsonrpc": "2.0", "id": 99, "method": "tools/call",
        "params": { "_meta": modern_meta(), "name": "execute_action",
                    "arguments": type_into(&page, "t0", false) } })
    .to_string();
    let stdio: Value =
        serde_json::from_str(&twin.stdio.handle_message(message.as_bytes()).unwrap()).unwrap();
    let broker: Value = serde_json::from_str(
        &twin
            .broker
            .connection()
            .handle_message(message.as_bytes())
            .unwrap(),
    )
    .unwrap();
    assert_eq!(stdio["result"]["structuredContent"]["status"], "simulated");
    assert!(refused_by_kind(&broker["result"]["structuredContent"]));
}

/// A broker with an in-memory grant store over `world`, and one client admitted with ticket 1
/// under `grant`.
fn ticketed_on(world: World, grant: Grant) -> (World, Arc<Grants>, Broker, BrokerConnection) {
    let grants = Arc::new(Grants::default());
    let broker = world.ticket_broker(grants.clone(), 8);
    grants.set(&ticket(1), Some(grant));
    let conn = broker.admit(ticket(1).into_bytes()).unwrap();
    (world, grants, broker, conn)
}

#[test]
fn it_41_a_type_delivered_under_click_and_type_replays_after_the_store_narrows_to_click_and_a_new_type_is_refused()
 {
    use ActionKindName::{Click, Type};
    let (world, grants, broker, mut conn) =
        ticketed_on(World::phased(0), allowing(Some(&[Click, Type])));
    let page = observe(&mut conn);
    let typed_arguments = type_into(&page, "t1", true);
    let typed = act(&mut conn, typed_arguments.clone());
    assert!(delivered(&typed), "{typed}");
    assert_eq!(world.phases().keys.load(Ordering::SeqCst), 1);
    let events = world.events();
    // The in-memory store narrows the grant to click.
    grants.set(&ticket(1), Some(allowing(Some(&[Click]))));
    assert_eq!(
        act(&mut conn, typed_arguments),
        typed,
        "the retry replays the stored result"
    );
    // The same identifier with other arguments, of the kind no longer allowed: a conflict.
    let conflict = act(&mut conn, type_into(&page, "t1", false));
    assert_eq!(code(&conflict), Some("REQUEST_CONFLICT"), "{conflict}");
    let page = observe(&mut conn);
    let fresh = act(&mut conn, type_into(&page, "t2", true));
    assert!(refused_by_kind(&fresh), "{fresh}");
    assert_eq!(world.events(), events, "no new event");
    assert_eq!(world.phases().keys.load(Ordering::SeqCst), 1, "no new keys");
    assert_eq!(spent_by(&broker, &conn), Some(1));
}

#[test]
fn it_41_store_widening_withdrawal_relisting_and_purge_keep_the_ceiling_and_a_new_ticket_can_simulate_type()
 {
    use ActionKindName::{Click, Type};
    let all = Some(&ActionKindName::ALL[..]);
    let (world, grants, broker, mut conn) =
        ticketed_on(World::new(), allowing(Some(&[Click, Type])));
    // Each tool call reads the store: {click, type}, then {click}.
    metrics(&mut conn);
    grants.set(&ticket(1), Some(allowing(Some(&[Click]))));
    metrics(&mut conn);
    grants.set(&ticket(1), Some(allowing(None)));
    let page = observe(&mut conn);
    let raised = act(&mut conn, type_into(&page, "w1", false));
    assert!(refused_by_kind(&raised), "a raise to no limit: {raised}");
    grants.set(&ticket(1), Some(allowing(all)));
    let raised = act(&mut conn, type_into(&page, "w2", false));
    assert!(
        refused_by_kind(&raised),
        "a raise to the three kinds: {raised}"
    );
    // Withdrawn: no grant is read, and the ceiling stays.
    grants.set(&ticket(1), None);
    let withdrawn = act(&mut conn, type_into(&page, "w3", false));
    assert!(refused_by_kind(&withdrawn), "a withdrawal: {withdrawn}");
    assert_eq!(
        act(&mut conn, click(&page, "w4", false))["status"],
        "simulated",
        "an allowed kind still dry-runs"
    );
    grants.set(&ticket(1), Some(allowing(all)));
    let relisted = act(&mut conn, type_into(&page, "w5", false));
    assert!(refused_by_kind(&relisted), "a relisting: {relisted}");
    world.operator.request_purge();
    let page = observe(&mut conn);
    assert!(!world.operator.purge_pending(), "the purge was honoured");
    let purged = act(&mut conn, type_into(&page, "w6", false));
    assert!(refused_by_kind(&purged), "a purge: {purged}");
    // Admit a new ticket whose grant lists all three kinds and check that it simulates type.
    grants.set(&ticket(2), Some(allowing(all)));
    let mut second = broker.admit(ticket(2).into_bytes()).unwrap();
    let page = observe(&mut second);
    let dry = act(&mut second, type_into(&page, "w7", false));
    assert_eq!(dry["status"], "simulated", "{dry}");
    assert_eq!(world.events(), 0);
}

#[test]
fn it_41_a_forbidden_kind_is_refused_by_kind_where_an_allowed_kind_gets_the_term_budget_or_lease_refusal()
 {
    let only_click = |budget: Option<u32>, term_ms: Option<u64>| Grant {
        action_kinds: Some(kind_set(&[ActionKindName::Click])),
        ..limited(budget, term_ms)
    };
    let rig = rig();
    // An ended term.
    let mut ended = rig.connect(Some(only_click(None, Some(1_000))));
    let page = see(&mut ended);
    rig.world.advance(ms(1_000));
    assert!(refused_by_kind(&act(
        &mut ended,
        type_into(&page, "o1", true)
    )));
    assert!(refused_by_kind(&act(
        &mut ended,
        type_into(&page, "o2", false)
    )));
    assert!(refused_for(
        &act(&mut ended, click(&page, "o3", true)),
        TERM_ENDED
    ));
    drop(ended);
    // A spent budget.
    let mut spent = rig.connect(Some(only_click(Some(0), None)));
    let page = observe(&mut spent);
    assert!(refused_by_kind(&act(
        &mut spent,
        scroll_on(&page, "o4", true)
    )));
    assert!(refused_for(
        &act(&mut spent, click(&page, "o5", true)),
        BUDGET_SPENT
    ));
    drop(spent);
    // Not the holder.
    let mut holder = rig.connect(Some(full()));
    let mut waiter = rig.connect(Some(only_click(None, None)));
    holder.acquire().unwrap();
    let page = observe(&mut holder);
    assert!(refused_by_kind(&act(
        &mut waiter,
        type_into(&page, "o6", true)
    )));
    assert!(refused_without_lease(&act(
        &mut waiter,
        click(&page, "o7", true)
    )));
    assert_eq!(rig.world.events(), 0);
}

#[test]
fn it_41_a_forbidden_kind_on_a_spent_snapshot_is_refused_by_kind_and_an_allowed_kind_is_stale() {
    let rig = rig();
    let mut conn = rig.connect(Some(allowing(Some(&[ActionKindName::Click]))));
    let page = observe(&mut conn);
    assert!(delivered(&act(&mut conn, click(&page, "p1", true))));
    // The delivery spent the published snapshot.
    let forbidden = act(&mut conn, type_into(&page, "p2", false));
    assert!(refused_by_kind(&forbidden), "{forbidden}");
    let allowed = act(&mut conn, click(&page, "p3", false));
    assert_eq!(code(&allowed), Some("STALE_SNAPSHOT"), "{allowed}");
    assert_eq!(rig.world.events(), 1);
}

#[test]
fn it_41_a_kind_refusal_at_lease_expiry_leaves_the_page_spent_only_when_the_lease_transfers_in_the_fixture()
 {
    const LEASE: Duration = Duration::from_millis(100);
    for (case, queued) in [("queued waiter", true), ("no waiter", false)] {
        // Use two clients in both cases. Only the transfer case puts the click-only client in the queue.
        let world = World::new();
        let broker = Broker::new(
            EngineConfig::new(SESSION),
            world.ports(),
            McpConfig::default(),
            LEASE,
            8,
        )
        .expect("a valid broker");
        let mut first = broker.connect(Some(full())).unwrap();
        let mut second = broker
            .connect(Some(allowing(Some(&[ActionKindName::Click]))))
            .unwrap();
        assert!(
            first.acquire() == Ok(Acquired::Renewed { number: 1 }),
            "{case}: the first client holds the initial lease"
        );
        if queued {
            assert!(
                second.acquire() == Ok(Acquired::Queued { position: 1 }),
                "{case}: the second client is first in the lease queue"
            );
        }
        // Publish the page while the first client still holds the lease.
        let page = observe(&mut first);
        world.advance(LEASE);
        // At the lease deadline the refused type is the first tool call to settle expiry.
        let refused = act_result(&mut second, type_into(&page, "x1", false));
        assert!(
            refused_by_kind(&refused["structuredContent"]),
            "{case}: the simulated type gets the kind refusal: {refused}"
        );
        let lease = lease_of(&refused);
        assert!(
            lease.is_some(),
            "{case}: the kind refusal includes a lease report"
        );
        let expected = if queued { "holder" } else { "none" };
        assert!(
            lease.is_some_and(|lease| lease["state"] == expected),
            "{case}: the kind refusal reports the expected lease standing: {refused}"
        );
        // Probe the same page after the refusal with a permitted simulated click and a fresh identifier.
        let click_result = act(&mut second, click(&page, "x2", false));
        if queued {
            assert!(
                code(&click_result) == Some("STALE_SNAPSHOT"),
                "{case}: the permitted click on the same page is stale after the transfer: {click_result}"
            );
        } else {
            assert!(
                click_result["status"] == "simulated",
                "{case}: the permitted click on the same page still simulates after expiry without a transfer: {click_result}"
            );
        }
        assert!(
            world.events() == 0,
            "{case}: the two requests hand no actions to the desktop"
        );
    }
}

#[test]
fn it_41_a_handed_grant_is_limited_by_its_kinds_and_a_client_without_a_grant_simulates_each_kind() {
    let rig = rig();
    let mut handed = rig.connect(Some(allowing(Some(&[ActionKindName::Scroll]))));
    let page = observe(&mut handed);
    assert!(refused_by_kind(&act(
        &mut handed,
        click(&page, "h1", false)
    )));
    assert_eq!(
        act(&mut handed, scroll_on(&page, "h2", false))["status"],
        "simulated"
    );
    drop(handed);
    let mut without = rig.connect(None);
    let page = observe(&mut without);
    for kind in ActionKindName::ALL {
        let id = format!("n-{}", kind.as_str());
        let dry = act(&mut without, of_kind(kind, &page, &id, false));
        assert_eq!(dry["status"], "simulated", "{kind:?}: {dry}");
    }
    let live = act(&mut without, click(&page, "n-live", true));
    assert_eq!(code(&live), Some("POLICY_DENIED"), "{live}");
    assert!(
        !refused_by_the_broker(&live),
        "the gate refuses it, not the broker: {live}"
    );
    drop(without);
    // An empty handshake reads no grant either.
    let broker = rig.world.ticket_broker(Arc::new(Grants::default()), 8);
    let mut empty = broker.admit(Vec::new()).unwrap();
    let page = observe(&mut empty);
    let dry = act(&mut empty, type_into(&page, "n-empty", false));
    assert_eq!(dry["status"], "simulated", "{dry}");
    assert_eq!(rig.world.events(), 0);
}

/// One client of the generated kinds run, and its limits as the test predicts them.
struct Kinded {
    conn: BrokerConnection,
    account: Account,
    /// The predicted kinds ceiling: `None` while no set has been read.
    ceiling: Option<BTreeSet<ActionKindName>>,
    /// The ticket it attached with, or the grant it was handed (`None` for no grant).
    ticket: Option<String>,
    handed: Option<Grant>,
    page: Option<Value>,
    /// The latest requests the engine answered for it, with their kind and result.
    recent: Vec<(Value, Value, ActionKindName)>,
}

impl Kinded {
    /// Reads `grant` as the broker does at a call's entry: the kinds ceiling becomes the
    /// intersection, and the budget and term as in IT-39. Returns whether the budget or term
    /// went down.
    fn read(&mut self, grant: &Grant) -> bool {
        self.ceiling = match (&self.ceiling, &grant.action_kinds) {
            (Some(held), Some(read)) => Some(held.intersection(read).copied().collect()),
            (Some(held), None) => Some(held.clone()),
            (None, read) => read.clone(),
        };
        self.account.read(grant)
    }

    fn allows(&self, kind: ActionKindName) -> bool {
        self.ceiling
            .as_ref()
            .is_none_or(|ceiling| ceiling.contains(&kind))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum KindSeen {
    ReportedInput,
    LiveKindRefusal,
    DryKindRefusal,
    ReplayOfForbiddenKind,
    IgnoredWidening,
    ForbiddenKindWithEndedTerm,
    Simulated,
    Conflict,
    Other,
}

/// No kinds limit, or one of the eight sets of kinds.
fn random_kinds(rng: &mut Rng) -> Option<BTreeSet<ActionKindName>> {
    let set = rng.below(9).checked_sub(1)?;
    Some(
        ActionKindName::ALL
            .into_iter()
            .enumerate()
            .filter(|(bit, _)| set & (1 << bit) != 0)
            .map(|(_, kind)| kind)
            .collect(),
    )
}

/// A grant with random limits: a budget, a term and a kinds set.
fn random_grant(rng: &mut Rng) -> Grant {
    let (budget, term_ms) = random_limits(rng);
    Grant {
        action_kinds: random_kinds(rng),
        ..limited(budget, term_ms)
    }
}

#[test]
#[allow(clippy::too_many_lines)] // one generated run: each kind of step beside its prediction
fn it_42_generated_steps_check_new_results_and_desktop_handoffs_against_the_kinds_ceiling() {
    const STEPS: usize = 8_000;
    const SLOTS: usize = 4;
    let world = World::new();
    let grants = Arc::new(Grants::default());
    let broker = world.ticket_broker(grants.clone(), SLOTS);
    let mut rng = Rng(0x0040_D142);
    let mut slots: Vec<Option<Kinded>> = (0..SLOTS).map(|_| None).collect();
    let (mut issued, mut next_request) = (0_u64, 0_u64);
    let mut seen: BTreeMap<KindSeen, usize> = BTreeMap::new();
    let mut reported = 0_usize;
    let mut footer = Footer::default();

    for step in 0..STEPS {
        let now = world.clock.now();
        let index = rng.below(SLOTS);
        let dice = rng.below(100);
        // The acting client's predicted ceiling at this step's call; `None` when nobody acts.
        let mut acting: Option<Option<BTreeSet<ActionKindName>>> = None;
        'step: {
            let Some(slot) = slots[index].as_mut() else {
                // Admit a client by ticket, or by hand with a grant or without one.
                let grant = random_grant(&mut rng);
                let (conn, ticket, handed) = match rng.below(10) {
                    0..=4 => {
                        issued += 1;
                        let presented = ticket(issued);
                        grants.set(&presented, Some(grant));
                        let conn = broker.admit(presented.clone().into_bytes()).unwrap();
                        (conn, Some(presented), None)
                    }
                    5..=8 => (
                        broker.connect(Some(grant.clone())).unwrap(),
                        None,
                        Some(grant),
                    ),
                    _ => (broker.connect(None).unwrap(), None, None),
                };
                slots[index] = Some(Kinded {
                    conn,
                    account: Account::new(now),
                    ceiling: None,
                    ticket,
                    handed,
                    page: None,
                    recent: Vec::new(),
                });
                break 'step;
            };
            // The grant this call will read: the store's, or the one handed in.
            let reads = |slot: &Kinded| match &slot.ticket {
                Some(presented) => grants.listed().get(&sha256(presented)).cloned(),
                None => slot.handed.clone(),
            };
            match dice {
                // Leave.
                0..=3 => {
                    let slot = slots[index].take().unwrap();
                    slot.conn.close();
                }
                // Edit the in-memory grant store: list the grant again with random limits
                // (which narrows, widens or keeps each one), or withdraw it.
                4..=13 => {
                    if let Some(presented) = &slot.ticket {
                        let edit = if rng.chance(15) {
                            None
                        } else {
                            Some(random_grant(&mut rng))
                        };
                        grants.set(presented, edit);
                    }
                }
                // Time passes (less often than in IT-39, so that terms leave room for deliveries).
                14..=17 => world.advance(ms(u64::try_from(100 + rng.below(1_400)).unwrap())),
                // The lease, through the methods (no tool call: the store is not asked); asked for more often than in IT-39.
                18..=33 => {
                    if rng.chance(80) {
                        let _ = slot.conn.acquire();
                    } else {
                        let _ = slot.conn.release();
                    }
                }
                // The operator's purge, honoured at the next request: it forgets every journal.
                34..=35 => {
                    world.operator.request_purge();
                    for slot in slots.iter_mut().flatten() {
                        slot.recent.clear();
                    }
                }
                // Observe, asking for the lease on the wire half of the time.
                36..=55 => {
                    if let Some(grant) = reads(slot) {
                        slot.read(&grant);
                    }
                    let arguments = if rng.chance(50) {
                        json!({ "lease": "acquire" })
                    } else {
                        json!({})
                    };
                    let page = observe_with(&mut slot.conn, arguments)["structuredContent"].clone();
                    if page["elements"].is_array() {
                        slot.page = Some(page);
                    }
                }
                // Act: a new request of a random kind (live or dry), a retry or a conflict.
                _ => {
                    let retry = dice >= 90 && !slot.recent.is_empty();
                    let conflict = !retry && dice >= 86 && !slot.recent.is_empty();
                    let (arguments, kind, known) = if retry || conflict {
                        let (arguments, result, kind) =
                            slot.recent[rng.below(slot.recent.len())].clone();
                        if conflict {
                            let mut other = arguments.clone();
                            other["dry_run"] = json!(arguments["dry_run"] != true);
                            (other, kind, Some(result))
                        } else {
                            (arguments, kind, Some(result))
                        }
                    } else {
                        let Some(page) = &slot.page else { break 'step };
                        next_request += 1;
                        let kind = ActionKindName::ALL[rng.below(3)];
                        let live = rng.chance(70);
                        let id = format!("g{next_request}");
                        (of_kind(kind, page, &id, live), kind, None)
                    };
                    // The grant this call reads, as the broker reads it at the call's entry.
                    let read = reads(slot);
                    if let Some(grant) = &read {
                        slot.read(grant);
                    }
                    acting = Some(slot.ceiling.clone());
                    let allowed = slot.allows(kind);
                    let live = arguments["dry_run"] == false;
                    let response = act(&mut slot.conn, arguments.clone());
                    assert_no_screen_text(&response);
                    let outcome = match &known {
                        Some(stored) if !conflict => {
                            assert_eq!(&response, stored, "step {step}: a retry replays");
                            if allowed {
                                KindSeen::Other
                            } else {
                                KindSeen::ReplayOfForbiddenKind
                            }
                        }
                        Some(_) => {
                            assert_eq!(code(&response), Some("REQUEST_CONFLICT"), "step {step}");
                            KindSeen::Conflict
                        }
                        None if !allowed => {
                            assert!(
                                refused_by_kind(&response),
                                "step {step}: a new {kind:?} outside the ceiling: {response}"
                            );
                            let widened = read.as_ref().is_some_and(|grant| {
                                grant
                                    .action_kinds
                                    .as_ref()
                                    .is_none_or(|kinds| kinds.contains(&kind))
                            });
                            if widened {
                                KindSeen::IgnoredWidening
                            } else if live && slot.account.term_ended(now) {
                                KindSeen::ForbiddenKindWithEndedTerm
                            } else if live {
                                KindSeen::LiveKindRefusal
                            } else {
                                KindSeen::DryKindRefusal
                            }
                        }
                        None if !live => {
                            assert!(!refused_by_the_broker(&response), "step {step}");
                            if response["status"] == "simulated" {
                                KindSeen::Simulated
                            } else {
                                KindSeen::Other
                            }
                        }
                        None if slot.account.term_ended(now) => {
                            assert!(
                                refused_for(&response, TERM_ENDED),
                                "step {step}: {response}"
                            );
                            KindSeen::Other
                        }
                        None if slot.account.budget_spent() => {
                            assert!(
                                refused_for(&response, BUDGET_SPENT),
                                "step {step}: {response}"
                            );
                            KindSeen::Other
                        }
                        None => {
                            assert!(
                                !refused_for(&response, TERM_ENDED)
                                    && !refused_for(&response, BUDGET_SPENT)
                                    && !refused_by_kind(&response),
                                "step {step}: {response}"
                            );
                            if reports_input(&response) {
                                // A new result that reports input must fit the budget in force at this call's entry.
                                assert!(
                                    slot.account
                                        .budget
                                        .is_none_or(|budget| slot.account.spent < u64::from(budget)),
                                    "step {step}: new input exceeded the budget ceiling at entry"
                                );
                                assert!(
                                    slot.account.end().is_none_or(|end| now < end),
                                    "step {step}: new input was reported for a call at or after the term's end"
                                );
                                slot.account.spent += 1;
                                reported += 1;
                                KindSeen::ReportedInput
                            } else {
                                KindSeen::Other
                            }
                        }
                    };
                    // Keep recent engine results for the generated retries and conflicts. Skip broker refusals.
                    if known.is_none() && !refused_by_the_broker(&response) {
                        slot.recent.push((arguments, response, kind));
                        if slot.recent.len() > 8 {
                            slot.recent.remove(0);
                        }
                    }
                    *seen.entry(outcome).or_default() += 1;
                }
            }
        }
        // After every step, compare connected clients, ledger counts, desktop handoffs and the
        // kinds of the actions handed during the step with the model.
        let counts: Vec<(ClientId, u64)> = slots
            .iter()
            .flatten()
            .map(|slot| (slot.conn.client(), slot.account.spent))
            .collect();
        let allowed = |kind: ActionKindName| {
            acting
                .as_ref()
                .is_some_and(|ceiling| ceiling.as_ref().is_none_or(|c| c.contains(&kind)))
        };
        footer.check(step, &world, &broker, &counts, reported, &allowed);
    }
    assert_eq!(
        footer.checked, STEPS,
        "the generated run did not check every step"
    );
    for outcome in [
        KindSeen::ReportedInput,
        KindSeen::LiveKindRefusal,
        KindSeen::DryKindRefusal,
        KindSeen::ReplayOfForbiddenKind,
        KindSeen::IgnoredWidening,
        KindSeen::ForbiddenKindWithEndedTerm,
        KindSeen::Simulated,
        KindSeen::Conflict,
    ] {
        assert!(
            seen.get(&outcome).copied().unwrap_or(0) > 0,
            "{outcome:?} never occurred: {seen:?}"
        );
    }
    let handed: BTreeSet<ActionKindName> = world
        .desktop
        .handed_actions()
        .iter()
        .map(|action| action.kind().name())
        .collect();
    assert_eq!(
        handed,
        kind_set(&ActionKindName::ALL),
        "the run handed each kind to the desktop at least once: {seen:?}"
    );
}

#[test]
fn it_42_four_threads_check_each_clients_results_and_desktop_handoffs() {
    behind_the_watchdog(four_threads_with_disjoint_kinds);
}

/// The whole threaded case of IT-42: four clients granted {click}, {type}, {scroll} and no kind
/// race for the lease; as holder, each sends one live action per turn, cycling through the three
/// kinds.
fn four_threads_with_disjoint_kinds(deadline: std::time::Instant) {
    /// The turns as the lease's holder each thread takes: two per kind.
    const ROUNDS: usize = 6;
    /// Each live action a thread sent, with its kind.
    type Outcomes = Vec<(ActionKindName, Value)>;
    use ActionKindName::{Click, Scroll, Type};
    let sets: [&[ActionKindName]; 4] = [&[Click], &[Type], &[Scroll], &[]];
    let world = World::new();
    let broker = world.broker(McpConfig::default(), sets.len());
    let connections: Vec<BrokerConnection> = sets
        .iter()
        .map(|kinds| broker.connect(Some(allowing(Some(kinds)))).unwrap())
        .collect();
    let barrier = std::sync::Barrier::new(sets.len());
    let results: Vec<(BrokerConnection, Outcomes)> = std::thread::scope(|scope| {
        let handles: Vec<_> = connections
            .into_iter()
            .zip(sets)
            .enumerate()
            .map(|(thread, (mut conn, kinds))| {
                let barrier = &barrier;
                let desktop = world.desktop.clone();
                scope.spawn(move || {
                    barrier.wait();
                    let mut live = Vec::new();
                    // A round is one turn as holder. A waiter asks again without losing its place.
                    // The holder releases after each attempt. Check the recorded live outcomes after the joins.
                    while live.len() < ROUNDS {
                        assert!(
                            std::time::Instant::now() < deadline,
                            "thread {thread} ran out of time"
                        );
                        let _ = conn.acquire();
                        let whole = observe_with(&mut conn, json!({}));
                        let holds =
                            lease_of(&whole).is_some_and(|lease| lease["state"] == "holder");
                        if holds {
                            let page = whole["structuredContent"].clone();
                            let kind = ActionKindName::ALL[live.len() % 3];
                            let id = format!("h{thread}-{}", live.len());
                            let before = desktop.handed_actions().len();
                            let response = act(&mut conn, of_kind(kind, &page, &id, true));
                            assert_no_screen_text(&response);
                            let after = desktop.handed_actions();
                            if kinds.contains(&kind) {
                                assert!(
                                    after.len() == before + 1,
                                    "an allowed turn adds one desktop handoff"
                                );
                                let observed = after[before].kind().name();
                                assert!(
                                    observed == kind,
                                    "the desktop handoff has the requested kind"
                                );
                            } else {
                                assert!(
                                    after.len() == before,
                                    "a kind refusal adds no desktop handoff"
                                );
                            }
                            live.push((kind, response));
                            conn.release().expect("the holder releases");
                        } else {
                            std::thread::yield_now();
                        }
                    }
                    (conn, live)
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });

    for ((conn, live), kinds) in results.iter().zip(sets) {
        for (kind, response) in live {
            if kinds.contains(kind) {
                assert!(
                    reports_input(response),
                    "{:?}: its own {kind:?} must report input: {response}",
                    conn.client()
                );
            } else {
                assert!(
                    refused_by_kind(response),
                    "{:?}: a {kind:?} outside its kinds must be refused by kind: {response}",
                    conn.client()
                );
            }
        }
    }
    // Check the aggregate handoff totals for this fixture.
    let handed = world.desktop.handed_actions();
    for kind in ActionKindName::ALL {
        assert_eq!(
            handed
                .iter()
                .filter(|action| action.kind().name() == kind)
                .count(),
            ROUNDS / 3,
            "{kind:?} handed to the desktop"
        );
    }
    assert_eq!(handed.len(), ROUNDS, "six actions reached the desktop");
    for (conn, _) in results {
        conn.close();
    }
}
