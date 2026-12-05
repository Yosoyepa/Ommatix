//! Engine flows over deterministic test doubles and a [`ManualClock`]. Tests that implement
//! a planned test carry its ID; their expected outcome follows the oracle case in brackets.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ommatix_domain::Scaling;
use ommatix_domain::bbox::BBox;
use ommatix_domain::fusion::{Actionability, Affordance, Control, Role, TextKind, Word};
use ommatix_domain::identity::ActionStatus;
use ommatix_domain::incremental::{BgraFrame, FullRefreshReason, PlanParams};

use super::*;
use crate::contract::{
    ActionKind, ErrorCode, ExpectedEffect, LabelSource, NextStep, ObservedEffect, ScrollDirection,
    ValidatedAction, WorkKind, Zone,
};
use crate::ports::{
    AccessibleElement, AccessiblePatterns, AccessibleRead, CapturedFrame, Clock, DeliveryReceipt,
    KeysStopped, LocalPolicy, TopLevelWindow, WindowOpacity,
};
use crate::{ManualClock, PortError};

const W: u32 = 640;
const H: u32 = 320;
const SESSION: &str = "test-session";
const APP: &str = "test-app";

fn bx(x0: f64, y0: f64, x1: f64, y1: f64) -> BBox {
    BBox::new(x0, y0, x1, y1).unwrap()
}

fn confirmed() -> Affordance {
    Affordance {
        actionability: Actionability::Confirmed,
        enabled: true,
        visible: true,
    }
}

/// What the doubles share: a scene painted into frames, failure switches and records.
#[derive(Debug)]
#[allow(clippy::struct_excessive_bools)] // independent switches of a test double
struct World {
    controls: Vec<Control>,
    words: Vec<Word>,
    epoch: u64,
    /// The scaling the capturer reports with each frame (RNF-07).
    scaling: Scaling,
    seq: u64,
    fail_capture: bool,
    fail_detect: bool,
    detect_calls: Vec<Vec<BBox>>,
    live: bool,
    receipt: Result<DeliveryReceipt, ()>,
    delivered: Vec<ValidatedAction>,
    /// Paints a mark after each delivery, as a UI reacting to input would.
    react_to_input: bool,
    reactions: u8,
    /// Captures after a delivery that still show the old screen before the reaction is
    /// painted: an application that redraws late.
    redraw_after_captures: u32,
    /// The reaction waiting to be painted and the captures left before it shows.
    pending_redraw: Option<u32>,
    /// What the actuator attests as the foreground application.
    foreground: Option<String>,
    /// Answers to the next foreground queries, before `foreground` takes over: a
    /// foreground that changes while the engine works.
    foreground_script: VecDeque<Option<String>>,
    /// Captures and deliveries, in order.
    events: Vec<&'static str>,
    /// 9x8 greyscale grids painted over a box at 2x2 pixels per cell (icons).
    textures: Vec<(BBox, Vec<u8>)>,
    /// Single pixels painted over the scene, as a blinking caret would be: `(x, y, colour)`.
    pixels: Vec<(u32, u32, [u8; 3])>,
    /// The accessibility tree of the foreground window (ADR-0017).
    accessible: Vec<AccessibleElement>,
    access_calls: Vec<Vec<BBox>>,
    fail_access: bool,
    /// A bounded walk: the provider returns at most this many of the elements it would
    /// find and reports the read as truncated (`None`: the whole tree).
    access_limit: Option<usize>,
    /// The accessibility provider reads keyboard focus (UI Automation on, ADR-0018).
    reads_focus: bool,
    /// Why the actuator refuses every `type` before sending anything (`delivery_refusal`).
    delivery_refusal: Option<String>,
    /// A check ended a paced delivery of keys: the actuator fails with this as its error's
    /// source, and a message that carries the agent's text, which the engine must not copy.
    keys_stopped: Option<KeysStopped>,
    /// The element with keyboard focus once `focus_script` is used up.
    focused: Option<AccessibleElement>,
    /// Answers to the next keyboard-focus reads: focus that arrives after the click.
    focus_script: VecDeque<Option<AccessibleElement>>,
    fail_focus: bool,
    /// The actuator delivers `type` in two phases.
    phased: bool,
    /// The focusing click repaints the screen (focus ring, caret), as a real UI does.
    react_to_click: bool,
    fail_keys: bool,
    clicks: Vec<ValidatedAction>,
    keys: Vec<ValidatedAction>,
    /// The foreground top-level window the actuator attests (ADR-0020), and the window at
    /// the action's point. `None`: the actuator cannot attest it.
    foreground_window: Option<TopLevelWindow>,
    top_windows: Option<Vec<TopLevelWindow>>,
    top_windows_script: VecDeque<Option<Vec<TopLevelWindow>>>,
    window_at_point: Option<TopLevelWindow>,
    /// What the actuator attests about the opacity of any window (ADR-0035): by default
    /// opaque with no rounded corner. `None`: it cannot attest it.
    opacity: Option<WindowOpacity>,
    /// Answers to the next opacity reads, before `opacity` takes over.
    opacity_script: VecDeque<Option<WindowOpacity>>,
    /// Answers to the next foreground-window reads, before `foreground_window` takes
    /// over: a window that changes while the engine works.
    foreground_window_script: VecDeque<Option<TopLevelWindow>>,
    /// How long one accessibility read takes on the clock (a late read, ADR-0025).
    access_delay: Duration,
    /// How long one capture takes on the clock, after the frame is stamped.
    advance_on_capture: Duration,
    /// The operator's stop, which the policy double reads (SEC-02). It is engaged by the
    /// operator, never by the engine.
    operator_stop: Arc<AtomicBool>,
    /// Engages the operator's stop when this event happens for the `n`th time in the sequence,
    /// counted from the last clear of `events`; one-shot.
    stop_at: Option<(&'static str, usize)>,
}

impl Default for World {
    fn default() -> Self {
        Self {
            controls: Vec::new(),
            words: Vec::new(),
            epoch: 1,
            scaling: Scaling::Dpi(96),
            seq: 0,
            fail_capture: false,
            fail_detect: false,
            detect_calls: Vec::new(),
            live: false,
            receipt: Ok(DeliveryReceipt {
                submitted: 2,
                inserted: 2,
            }),
            delivered: Vec::new(),
            react_to_input: false,
            reactions: 0,
            redraw_after_captures: 0,
            pending_redraw: None,
            foreground: Some(APP.into()),
            foreground_script: VecDeque::new(),
            events: Vec::new(),
            textures: Vec::new(),
            pixels: Vec::new(),
            accessible: Vec::new(),
            access_calls: Vec::new(),
            fail_access: false,
            access_limit: None,
            reads_focus: false,
            delivery_refusal: None,
            keys_stopped: None,
            focused: None,
            focus_script: VecDeque::new(),
            fail_focus: false,
            phased: false,
            react_to_click: false,
            fail_keys: false,
            clicks: Vec::new(),
            keys: Vec::new(),
            foreground_window: None,
            top_windows: None,
            top_windows_script: VecDeque::new(),
            window_at_point: None,
            opacity: Some(WindowOpacity {
                corner_exclusion_px: 0,
            }),
            opacity_script: VecDeque::new(),
            foreground_window_script: VecDeque::new(),
            access_delay: Duration::ZERO,
            advance_on_capture: Duration::ZERO,
            operator_stop: Arc::new(AtomicBool::new(false)),
            stop_at: None,
        }
    }
}

impl World {
    /// A UI that reacts to input paints a mark, at once or after a few captures.
    fn repaint_after_input(&mut self) {
        if self.react_to_input {
            if self.redraw_after_captures == 0 {
                self.reactions = self.reactions.wrapping_add(1);
            } else {
                self.pending_redraw = Some(self.redraw_after_captures);
            }
        }
    }

    /// Records an event of the sequence. When the operator waits for it, the operator engages
    /// the stop right here: the sequence goes on, and the engine reads the stop at its next check.
    fn note(&mut self, event: &'static str) {
        self.events.push(event);
        let Some((waited, nth)) = self.stop_at else {
            return;
        };
        if waited == event && self.events.iter().filter(|e| **e == event).count() == nth {
            self.stop_at = None;
            self.operator_stop.store(true, Ordering::SeqCst);
        }
    }
}

type Shared = Arc<Mutex<World>>;

fn lock(w: &Shared) -> MutexGuard<'_, World> {
    w.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Paints every item as a filled rectangle whose colour derives from its index.
fn render(world: &World) -> BgraFrame {
    let stride = 4 * W as usize;
    let mut px = vec![0u8; stride * H as usize];
    let mut paint = |b: &BBox, colour: [u8; 3]| {
        let x0 = b.x0().max(0.0) as usize;
        let y0 = b.y0().max(0.0) as usize;
        let x1 = (b.x1().ceil() as usize).min(W as usize);
        let y1 = (b.y1().ceil() as usize).min(H as usize);
        for y in y0..y1 {
            for x in x0..x1 {
                let i = y * stride + 4 * x;
                px[i..i + 3].copy_from_slice(&colour);
                px[i + 3] = 255;
            }
        }
    };
    for (i, c) in world.controls.iter().enumerate() {
        paint(&c.bbox, [40 + i as u8 * 20, 100, 200]);
    }
    for (i, w) in world.words.iter().enumerate() {
        paint(&w.bbox, [10, 10 + i as u8 * 20, 10]);
    }
    if world.reactions > 0 {
        paint(&bx(600.0, 300.0, 610.0, 310.0), [255, world.reactions, 0]);
    }
    for (b, grid) in &world.textures {
        let (x0, y0) = (b.x0() as usize, b.y0() as usize);
        for y in y0..y0 + 16 {
            for x in x0..x0 + 18 {
                let v = grid[(y - y0) / 2 * 9 + (x - x0) / 2];
                let i = y * stride + 4 * x;
                px[i..i + 4].copy_from_slice(&[v, v, v, 255]);
            }
        }
    }
    for &(x, y, colour) in &world.pixels {
        let i = y as usize * stride + 4 * x as usize;
        px[i..i + 3].copy_from_slice(&colour);
        px[i + 3] = 255;
    }
    BgraFrame::new(W, H, stride, world.epoch, px).unwrap()
}

struct Capturer(Shared, Arc<ManualClock>);

impl FrameCapturer for Capturer {
    fn name(&self) -> &'static str {
        "test-capturer"
    }

    fn capture(&mut self) -> Result<CapturedFrame, PortError> {
        let mut w = lock(&self.0);
        if w.fail_capture {
            return Err(PortError::new("test-capturer", "gone"));
        }
        w.seq += 1;
        w.note("capture");
        match w.pending_redraw {
            Some(0) => {
                w.reactions = w.reactions.wrapping_add(1);
                w.pending_redraw = None;
            }
            Some(n) => w.pending_redraw = Some(n - 1),
            None => {}
        }
        let captured = CapturedFrame {
            frame: render(&w),
            frame_seq: w.seq,
            captured_at: self.1.now(),
            scaling: w.scaling,
        };
        // A capture that takes time: the clock moves on once the frame is stamped.
        let took = w.advance_on_capture;
        drop(w);
        self.1.advance(took);
        Ok(captured)
    }
}

struct Detector(Shared);

impl VisionDetector for Detector {
    fn name(&self) -> &'static str {
        "test-detector"
    }

    fn models_loaded(&self) -> bool {
        false
    }

    fn detect(&mut self, _: &BgraFrame, regions: &[BBox]) -> Result<Vec<Control>, PortError> {
        let mut w = lock(&self.0);
        w.detect_calls.push(regions.to_vec());
        if w.fail_detect {
            return Err(PortError::new("test-detector", "model crashed"));
        }
        Ok(w.controls
            .iter()
            .filter(|c| regions.iter().any(|r| r.overlaps(&c.bbox)))
            .cloned()
            .collect())
    }
}

struct Recognizer(Shared);

impl TextRecognizer for Recognizer {
    fn name(&self) -> &'static str {
        "test-recognizer"
    }

    fn recognize(&mut self, _: &BgraFrame, regions: &[BBox]) -> Result<Vec<Word>, PortError> {
        let w = lock(&self.0);
        Ok(w.words
            .iter()
            .filter(|t| regions.iter().any(|r| r.overlaps(&t.bbox)))
            .cloned()
            .collect())
    }
}

/// The accessibility provider double: returns the elements overlapping the regions, like
/// the detector double, and records each call. A read takes `access_delay` on the clock.
struct Access(Shared, Arc<ManualClock>);

impl AccessibilityProvider for Access {
    fn name(&self) -> &'static str {
        "test-accessibility"
    }

    fn snapshot(&mut self, regions: &[BBox]) -> Result<AccessibleRead, PortError> {
        let mut w = lock(&self.0);
        w.access_calls.push(regions.to_vec());
        if w.fail_access {
            return Err(PortError::new("test-accessibility", "tree unavailable"));
        }
        let mut elements: Vec<AccessibleElement> = w
            .accessible
            .iter()
            .filter(|e| regions.iter().any(|r| r.overlaps(&e.bbox)))
            .cloned()
            .collect();
        let truncated = w.access_limit.is_some_and(|n| elements.len() > n);
        if let Some(n) = w.access_limit {
            elements.truncate(n);
        }
        let took = w.access_delay;
        drop(w);
        self.1.advance(took);
        Ok(AccessibleRead {
            elements,
            truncated,
        })
    }

    fn reads_keyboard_focus(&self) -> bool {
        lock(&self.0).reads_focus
    }

    fn keyboard_focus(&mut self) -> Result<Option<AccessibleElement>, PortError> {
        let mut w = lock(&self.0);
        w.note("focus");
        if w.fail_focus {
            return Err(PortError::new("test-accessibility", "focus unavailable"));
        }
        Ok(match w.focus_script.pop_front() {
            Some(answer) => answer,
            None => w.focused.clone(),
        })
    }
}

struct Actuator(Shared);

impl OsActuator for Actuator {
    fn name(&self) -> &'static str {
        "test-actuator"
    }

    fn is_live(&self) -> bool {
        lock(&self.0).live
    }

    fn foreground_application(&self) -> Option<String> {
        let mut w = lock(&self.0);
        w.note("foreground");
        match w.foreground_script.pop_front() {
            Some(answer) => answer,
            None => w.foreground.clone(),
        }
    }

    fn foreground_window(&self) -> Option<TopLevelWindow> {
        let mut w = lock(&self.0);
        w.note("foreground_window");
        match w.foreground_window_script.pop_front() {
            Some(answer) => answer,
            None => w.foreground_window.clone(),
        }
    }

    fn top_level_windows(&self) -> Option<Vec<TopLevelWindow>> {
        let mut w = lock(&self.0);
        w.note("windows");
        w.top_windows_script
            .pop_front()
            .unwrap_or_else(|| w.top_windows.clone())
    }

    fn window_at(&self, _point: (f64, f64)) -> Option<TopLevelWindow> {
        let mut w = lock(&self.0);
        w.note("window_at");
        w.window_at_point.clone()
    }

    fn window_opacity(&self, _window: &TopLevelWindow) -> Option<WindowOpacity> {
        let mut w = lock(&self.0);
        match w.opacity_script.pop_front() {
            Some(answer) => answer,
            None => w.opacity,
        }
    }

    /// Like the real actuator's pacing: only a `type` is refused.
    fn delivery_refusal(&self, kind: &ActionKind) -> Option<String> {
        matches!(kind, ActionKind::Type { .. })
            .then(|| lock(&self.0).delivery_refusal.clone())
            .flatten()
    }

    fn deliver(&mut self, action: &ValidatedAction) -> Result<DeliveryReceipt, PortError> {
        let mut w = lock(&self.0);
        w.note("deliver");
        if let Some(stop) = w.keys_stopped {
            return Err(stopped_with_the_text(stop, action));
        }
        w.delivered.push(action.clone());
        w.repaint_after_input();
        w.receipt
            .map_err(|()| PortError::new("test-actuator", "injection failed"))
    }

    fn delivers_in_phases(&self) -> bool {
        lock(&self.0).phased
    }

    fn deliver_focus_click(
        &mut self,
        action: &ValidatedAction,
    ) -> Result<DeliveryReceipt, PortError> {
        let mut w = lock(&self.0);
        w.note("click");
        w.clicks.push(action.clone());
        if w.react_to_click {
            w.reactions = w.reactions.wrapping_add(1);
        }
        w.receipt
            .map_err(|()| PortError::new("test-actuator", "injection failed"))
    }

    fn deliver_keys(&mut self, action: &ValidatedAction) -> Result<DeliveryReceipt, PortError> {
        let mut w = lock(&self.0);
        w.note("keys");
        if w.fail_keys {
            return Err(PortError::new("test-actuator", "injection failed"));
        }
        if let Some(stop) = w.keys_stopped {
            return Err(stopped_with_the_text(stop, action));
        }
        w.keys.push(action.clone());
        w.repaint_after_input();
        w.receipt
            .map_err(|()| PortError::new("test-actuator", "injection failed"))
    }
}

/// The error of an actuator whose paced delivery a check ended. Its free-form message holds
/// the text of the action, as a careless adapter's could: the engine tells the agent from the
/// typed source and must not copy this.
fn stopped_with_the_text(stop: KeysStopped, action: &ValidatedAction) -> PortError {
    let text = match action.kind() {
        ActionKind::Type { text } => text.clone(),
        _ => String::new(),
    };
    PortError::new("test-actuator", format!("stopped while typing {text}")).with_source(stop)
}

/// The operator's policy; the queue answers the next reads before the base policy takes
/// over (an operator acting while the engine works). The third field is the operator's
/// purge file (`[safety] purge_file`); the fourth is the operator's stop, which reads as
/// engaged whatever the other answers say (SEC-02).
#[derive(Debug, Default)]
struct Policy(
    Mutex<LocalPolicy>,
    Mutex<VecDeque<LocalPolicy>>,
    PurgeFile,
    Arc<AtomicBool>,
);

/// The operator's purge file, as the tests make it. Each creation is a new instance of the
/// file, and the engine honours each instance once: `ConfigPolicy` keys the file on its
/// modification time and size, and the tests count creations instead.
#[derive(Debug, Default)]
struct PurgeFile {
    /// Instances the operator has created.
    created: AtomicU64,
    /// The last instance the engine honoured.
    honoured: AtomicU64,
    /// Purges the engine reported.
    purges: AtomicU64,
    /// The operator creates an instance on the next policy read: the operator acting while
    /// the engine works on a request.
    create_on_read: AtomicBool,
}

impl PurgeFile {
    fn create(&self) {
        self.created.fetch_add(1, Ordering::SeqCst);
    }

    fn purges(&self) -> u64 {
        self.purges.load(Ordering::SeqCst)
    }
}

impl PolicyStore for Policy {
    fn current(&self) -> LocalPolicy {
        if self.2.create_on_read.swap(false, Ordering::SeqCst) {
            self.2.create();
        }
        let next = self
            .1
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front();
        let mut policy = next.unwrap_or_else(|| {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        });
        policy.stopped |= self.3.load(Ordering::SeqCst);
        policy
    }

    fn purge_requested(&self) -> bool {
        self.2.created.load(Ordering::SeqCst) != self.2.honoured.load(Ordering::SeqCst)
    }

    fn purge_done(&self) {
        let created = self.2.created.load(Ordering::SeqCst);
        self.2.honoured.store(created, Ordering::SeqCst);
        self.2.purges.fetch_add(1, Ordering::SeqCst);
    }
}

struct Rig {
    engine: Engine,
    world: Shared,
    clock: Arc<ManualClock>,
    policy: Arc<Policy>,
}

impl Rig {
    fn world(&self) -> MutexGuard<'_, World> {
        lock(&self.world)
    }

    fn set_policy(&self, policy: LocalPolicy) {
        *self.policy.0.lock().unwrap_or_else(PoisonError::into_inner) = policy;
    }

    /// The policy the next reads return, in order, before the base policy takes over.
    fn script_policy(&self, reads: impl IntoIterator<Item = LocalPolicy>) {
        self.policy
            .1
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend(reads);
    }

    /// The operator engages the stop now (SEC-02): the next policy read reports it.
    fn engage_operator_stop(&self) {
        self.policy.3.store(true, Ordering::SeqCst);
    }

    /// The operator clears the stop.
    fn clear_operator_stop(&self) {
        self.policy.3.store(false, Ordering::SeqCst);
    }

    /// The operator engages the stop when `event` happens for the `nth` time in the sequence.
    fn stop_at(&self, event: &'static str, nth: usize) {
        self.world().stop_at = Some((event, nth));
    }

    fn observe(&mut self) -> ObservePage {
        self.engine
            .observe_screen(&ObserveRequest::default())
            .unwrap()
    }

    fn observe_with(&mut self, request: &ObserveRequest) -> Result<ObservePage, ToolError> {
        self.engine.observe_screen(request)
    }

    /// The element of `page` whose label is `label`.
    fn id_of(page: &ObservePage, label: &str) -> (String, u64) {
        let e = page
            .elements
            .iter()
            .find(|e| e.label == label)
            .unwrap_or_else(|| panic!("no element labelled {label:?}"));
        (e.target_id.to_string(), e.revision)
    }

    fn action(
        page: &ObservePage,
        label: &str,
        request_id: &str,
        action: ActionKind,
    ) -> ActionRequest {
        let (target_id, expected_revision) = Self::id_of(page, label);
        ActionRequest {
            request_id: request_id.into(),
            session_id: page.session_id.clone(),
            snapshot_id: page.snapshot_id.clone(),
            geometry_epoch: page.geometry_epoch,
            target_id,
            expected_revision,
            action,
            dry_run: true,
            expected_effect: ExpectedEffect::None,
        }
    }
}

/// A form: "Name" to the left of an input, a Save button and a Cancel button, each with
/// its caption inside.
fn form() -> World {
    let input = bx(100.0, 40.0, 300.0, 70.0);
    let save = bx(400.0, 250.0, 480.0, 280.0);
    let cancel = bx(500.0, 250.0, 580.0, 280.0);
    World {
        controls: vec![
            Control {
                bbox: input,
                role: Role::Input,
                affordance: confirmed(),
            },
            Control {
                bbox: save,
                role: Role::Button,
                affordance: confirmed(),
            },
            Control {
                bbox: cancel,
                role: Role::Button,
                affordance: confirmed(),
            },
        ],
        words: vec![
            Word::new("Name", bx(40.0, 48.0, 90.0, 62.0)),
            Word::new("hello", bx(110.0, 48.0, 160.0, 62.0)),
            Word::new("Save", bx(420.0, 258.0, 460.0, 272.0)),
            Word::new("Cancel", bx(515.0, 258.0, 565.0, 272.0)),
        ],
        ..World::default()
    }
}

fn rig(world: World) -> Rig {
    rig_with(world, EngineConfig::new(SESSION))
}

fn rig_with(world: World, config: EngineConfig) -> Rig {
    let world = Arc::new(Mutex::new(world));
    let clock = Arc::new(ManualClock::new());
    let operator_stop = lock(&world).operator_stop.clone();
    let policy = Arc::new(Policy(
        Mutex::default(),
        Mutex::default(),
        PurgeFile::default(),
        operator_stop,
    ));
    let engine = Engine::new(
        config,
        Ports {
            capturer: Box::new(Capturer(world.clone(), clock.clone())),
            detector: Box::new(Detector(world.clone())),
            recognizer: Box::new(Recognizer(world.clone())),
            accessibility: Box::new(Access(world.clone(), clock.clone())),
            actuator: Box::new(Actuator(world.clone())),
            policy: policy.clone(),
            clock: clock.clone(),
        },
    );
    Rig {
        engine,
        world,
        clock,
        policy,
    }
}

fn live_policy() -> LocalPolicy {
    LocalPolicy {
        actuation_enabled: true,
        allowed_applications: vec![APP.into()],
        ..LocalPolicy::default()
    }
}

fn error_code(result: &ActionResult) -> Option<ErrorCode> {
    result.error.as_ref().map(|e| e.code)
}

// ---- observe_screen ----

#[test]
fn the_first_observation_publishes_a_sorted_full_snapshot() {
    let mut r = rig(form());
    r.clock.advance(Duration::from_millis(5));
    let page = r.observe();
    r.clock.advance(Duration::from_millis(7));

    assert_eq!(page.session_id, SESSION);
    assert_eq!(page.snapshot_id, "s1");
    assert_eq!((page.geometry_epoch, page.frame_seq), (1, 1));
    assert!(!page.degraded && !page.truncated());
    assert_eq!(page.total_elements, 3);
    let summary: Vec<_> = page
        .elements
        .iter()
        .map(|e| {
            (
                e.target_id.to_string(),
                e.role,
                e.label.as_str(),
                e.label_source,
            )
        })
        .collect();
    // IDs in reading order; "Name" labels the input, the captions label the buttons, and
    // "hello" is the input's (redacted) value, not an element.
    assert_eq!(
        summary,
        vec![
            ("e1".into(), Role::Input, "Name", LabelSource::Ocr),
            ("e2".into(), Role::Button, "Save", LabelSource::Ocr),
            ("e3".into(), Role::Button, "Cancel", LabelSource::Ocr),
        ]
    );
    assert!(page.elements.iter().all(|e| e.text.is_none()));
    assert!(page.elements.iter().all(|e| e.zone == Zone::Unknown));
    assert_eq!(page.elements[0].enabled, Some(true));
    // The page was built right after the commit, on the same virtual instant.
    assert_eq!(page.age_ms, 0);
    let again = r
        .observe_with(&ObserveRequest {
            limit: 1,
            ..ObserveRequest::default()
        })
        .unwrap();
    assert_eq!(again.age_ms, 0, "a new observation is a new capture");
}

#[test]
fn orphan_words_are_text_nodes_that_are_never_actionable() {
    let mut world = form();
    world
        .words
        .push(Word::new("Welcome", bx(300.0, 150.0, 380.0, 165.0)));
    let mut r = rig(world);
    let page = r.observe();
    let node = page.elements.iter().find(|e| e.label == "Welcome").unwrap();
    assert_eq!(node.role, Role::TextNode);
    assert_eq!(node.actionability, Actionability::Unknown);
    assert_eq!((node.enabled, node.visible), (None, Some(true)));

    let click = Rig::action(&page, "Welcome", "r1", ActionKind::Click);
    let result = r.engine.execute_action(&click);
    assert_eq!(result.status, ActionStatus::Rejected);
    assert_eq!(error_code(&result), Some(ErrorCode::NotActionable));
}

#[test]
fn values_need_both_the_request_and_the_local_policy() {
    let mut r = rig(form());
    let asked = ObserveRequest {
        include_values: true,
        ..ObserveRequest::default()
    };
    let page = r.observe_with(&asked).unwrap();
    assert!(
        page.elements.iter().all(|e| e.text.is_none()),
        "policy denies"
    );

    r.set_policy(LocalPolicy {
        include_values: true,
        ..LocalPolicy::default()
    });
    let page = r.observe_with(&asked).unwrap();
    let input = page
        .elements
        .iter()
        .find(|e| e.role == Role::Input)
        .unwrap();
    assert_eq!(input.text, Some(("hello".into(), TextKind::Unknown)));
    assert!(
        page.elements
            .iter()
            .filter(|e| e.role != Role::Input)
            .all(|e| e.text.is_none())
    );
    let page = r.observe();
    assert!(page.elements.iter().all(|e| e.text.is_none()), "not asked");
}

#[test]
fn a_query_filters_the_view_and_never_removes_elements_from_the_registry() {
    let mut r = rig(form());
    let all = r.observe();
    let filtered = r
        .observe_with(&ObserveRequest {
            query: Some("  SAVE ".into()),
            ..ObserveRequest::default()
        })
        .unwrap();
    assert_eq!(filtered.total_elements, 1);
    assert_eq!(filtered.elements[0].label, "Save");
    // Values are not searchable unless they are shown.
    let hidden = r
        .observe_with(&ObserveRequest {
            query: Some("hello".into()),
            ..ObserveRequest::default()
        })
        .unwrap();
    assert_eq!(hidden.total_elements, 0);

    let after = r.observe();
    assert_eq!(after.snapshot_id, "s4");
    let ids = |p: &ObservePage| {
        p.elements
            .iter()
            .map(|e| (e.target_id, e.revision))
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&after), ids(&all), "same tracks, same revisions");
}

#[test]
fn pagination_is_stable_within_a_snapshot_and_rejected_after_a_new_one() {
    let mut world = form();
    for i in 0..4u8 {
        let x = 40.0 + f64::from(i) * 60.0;
        world
            .words
            .push(Word::new(format!("w{i}"), bx(x, 150.0, x + 40.0, 165.0)));
    }
    let mut r = rig(world);
    let page_size = ObserveRequest {
        limit: 3,
        ..ObserveRequest::default()
    };
    let first = r.observe_with(&page_size).unwrap();
    assert_eq!(first.total_elements, 7);
    assert_eq!(first.elements.len(), 3);
    let cursor = first.next_cursor.clone().expect("truncated");
    assert!(cursor.len() <= crate::contract::limits::MAX_CURSOR_CHARS);

    let next = ObserveRequest {
        cursor: Some(cursor.clone()),
        ..page_size.clone()
    };
    let second = r.observe_with(&next).unwrap();
    assert_eq!(second.snapshot_id, first.snapshot_id);
    assert_eq!(second.frame_seq, first.frame_seq, "a cursor never captures");
    assert_eq!(second, r.observe_with(&next).unwrap(), "stable");
    let third = r
        .observe_with(&ObserveRequest {
            cursor: second.next_cursor.clone(),
            ..page_size.clone()
        })
        .unwrap();
    assert_eq!(third.elements.len(), 1);
    assert!(!third.truncated());
    let mut seen: Vec<_> = [&first, &second, &third]
        .iter()
        .flat_map(|p| p.elements.iter().map(|e| e.target_id))
        .collect();
    let all = seen.clone();
    seen.sort();
    seen.dedup();
    assert_eq!(seen, all, "pages are disjoint and sorted by ID");
    assert_eq!(seen.len(), 7);

    // A cursor bound to another query or value mode is not honoured.
    let other_query = ObserveRequest {
        query: Some("w".into()),
        ..next.clone()
    };
    let err = r.observe_with(&other_query).unwrap_err();
    assert_eq!(err.code, ErrorCode::StaleSnapshot);

    // Malformed cursors are stale, not internal errors.
    for bad in ["x", "1.3.0.zz", "1.999.0.0000000000000000"] {
        let err = r
            .observe_with(&ObserveRequest {
                cursor: Some(bad.into()),
                ..page_size.clone()
            })
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::StaleSnapshot, "{bad}");
    }

    r.observe();
    let err = r.observe_with(&next).unwrap_err();
    assert_eq!(
        (err.code, err.retryable, err.next_step),
        (ErrorCode::StaleSnapshot, false, NextStep::ObserveAgain)
    );
}

#[test]
fn a_policy_change_between_pages_invalidates_the_cursor() {
    let mut r = rig(form());
    r.set_policy(LocalPolicy {
        include_values: true,
        ..LocalPolicy::default()
    });
    let asked = ObserveRequest {
        limit: 2,
        include_values: true,
        ..ObserveRequest::default()
    };
    let first = r.observe_with(&asked).unwrap();
    let next = ObserveRequest {
        cursor: first.next_cursor.clone(),
        ..asked.clone()
    };
    assert!(r.observe_with(&next).is_ok(), "same effective view");

    // The operator withdraws values: the view the cursor paged no longer exists.
    r.set_policy(LocalPolicy::default());
    let err = r.observe_with(&next).unwrap_err();
    assert_eq!(
        (err.code, err.next_step),
        (ErrorCode::StaleSnapshot, NextStep::ObserveAgain)
    );
}

#[test]
fn only_planned_regions_reach_the_detector() {
    let mut r = rig(form());
    r.observe();
    assert_eq!(
        r.world().detect_calls,
        vec![vec![bx(0.0, 0.0, f64::from(W), f64::from(H))]],
        "the first observation is a full refresh"
    );

    // Nothing changed: no inference at all, but still a new snapshot.
    let page = r.observe();
    assert_eq!(page.snapshot_id, "s2");
    assert_eq!(r.world().detect_calls.len(), 1);

    // Move the Cancel button a little: only the region around it is analysed.
    {
        let mut w = r.world();
        w.controls[2].bbox = bx(502.0, 250.0, 582.0, 280.0);
        w.words[3].bbox = bx(517.0, 258.0, 567.0, 272.0);
    }
    let page = r.observe();
    let calls = r.world().detect_calls.clone();
    assert_eq!(calls.len(), 2);
    let regions = &calls[1];
    assert_eq!(regions, &vec![bx(400.0, 160.0, 640.0, 320.0)]);
    let full = bx(0.0, 0.0, f64::from(W), f64::from(H));
    assert!(regions.iter().all(|reg| *reg != full));
    // The Save button overlaps the halo, so it was re-analysed too; the input was not, and
    // its evidence was kept.
    let (cancel, rev) = Rig::id_of(&page, "Cancel");
    assert_eq!(
        (cancel.as_str(), rev),
        ("e3", 2),
        "moved: same ID, new revision"
    );
    assert_eq!(Rig::id_of(&page, "Name"), ("e1".into(), 1));
    assert_eq!(page.total_elements, 3);
}

#[test]
fn a_capture_failure_is_retryable_and_publishes_nothing() {
    let mut r = rig(form());
    let page = r.observe();
    r.world().fail_capture = true;
    let err = r.observe_with(&ObserveRequest::default()).unwrap_err();
    assert_eq!(
        (err.code, err.retryable, err.next_step),
        (ErrorCode::CaptureUnavailable, true, NextStep::ObserveAgain)
    );
    assert_eq!(r.engine.engine_metrics().observations, 1);
    // The screen may have changed unseen: the old snapshot is no evidence to act on.
    let click = Rig::action(&page, "Save", "r1", ActionKind::Click);
    let result = r.engine.execute_action(&click);
    assert_eq!(result.status, ActionStatus::Rejected);
    assert_eq!(error_code(&result), Some(ErrorCode::StaleSnapshot));

    r.world().fail_capture = false;
    let page = r.observe();
    let click = Rig::action(&page, "Save", "r2", ActionKind::Click);
    assert_eq!(
        r.engine.execute_action(&click).status,
        ActionStatus::Simulated
    );
}

#[test]
fn an_unplannable_frame_blocks_actions() {
    let mut r = rig(form());
    let page = r.observe();
    r.engine.config.plan.tile_size = 0;
    let err = r.observe_with(&ObserveRequest::default()).unwrap_err();
    assert_eq!(
        (err.code, err.retryable, err.next_step),
        (ErrorCode::UnsupportedGeometry, false, NextStep::Stop)
    );
    assert_eq!(r.engine.engine_metrics().observations, 1);
    let click = Rig::action(&page, "Save", "r1", ActionKind::Click);
    let result = r.engine.execute_action(&click);
    assert_eq!(error_code(&result), Some(ErrorCode::StaleSnapshot));
}

#[test]
fn a_frame_with_epoch_zero_is_not_published() {
    // Not even as the first observation.
    let mut fresh = rig(World { epoch: 0, ..form() });
    let err = fresh.observe_with(&ObserveRequest::default()).unwrap_err();
    assert_eq!(err.code, ErrorCode::UnsupportedGeometry);
    assert_eq!(fresh.engine.engine_metrics().observations, 0);
    assert_eq!(fresh.world().detect_calls.len(), 0);

    let mut r = rig(form());
    let page = r.observe();
    r.world().epoch = 0;
    let err = r.observe_with(&ObserveRequest::default()).unwrap_err();
    assert_eq!(
        (err.code, err.retryable, err.next_step),
        (ErrorCode::UnsupportedGeometry, false, NextStep::Stop)
    );
    assert_eq!(r.engine.engine_metrics().observations, 1);
    let click = Rig::action(&page, "Save", "r1", ActionKind::Click);
    assert_eq!(
        error_code(&r.engine.execute_action(&click)),
        Some(ErrorCode::StaleSnapshot)
    );
}

// ---- display profile (RNF-07, ADR-0031) ----

/// RNF-07 (chapter 03), ADR-0031: a monitor scaled outside the dossier's profile (100, 125 and
/// 150 %) is refused with UNSUPPORTED_GEOMETRY before anything is planned, inferred or
/// published, and the refusal leaves the identities of the last snapshot alone.
#[test]
fn a_scaling_outside_the_dpi_profile_is_refused_and_publishes_nothing() {
    let mut r = rig(form());
    let page = r.observe();
    let detections = r.world().detect_calls.len();
    r.world().scaling = Scaling::Dpi(168); // 175 %
    let refused = r.observe_with(&ObserveRequest::default()).unwrap_err();
    assert_eq!(
        (refused.code, refused.retryable, refused.next_step),
        (ErrorCode::UnsupportedGeometry, false, NextStep::Stop)
    );
    // Deterministic: the same refusal again, and nothing ran for it.
    assert_eq!(
        r.observe_with(&ObserveRequest::default()).unwrap_err(),
        refused
    );
    assert_eq!(r.world().detect_calls.len(), detections, "no inference ran");
    assert_eq!(
        r.engine.engine_metrics().observations,
        1,
        "nothing was published"
    );
    // Back in the profile the screen is served again, with the same identities.
    r.world().scaling = Scaling::Dpi(96);
    let back = r.observe();
    assert_eq!(Rig::id_of(&back, "Save"), Rig::id_of(&page, "Save"));
    assert_eq!(r.engine.engine_metrics().observations, 2);
}

/// RNF-07, ADR-0031: the profile's three scalings and a scaling the adapter cannot tell are
/// served. Only a known scaling outside the profile is refused.
#[test]
fn the_dpi_profile_and_an_unknown_scaling_are_served() {
    let mut r = rig(form());
    for scaling in [
        Scaling::Dpi(96),
        Scaling::Dpi(120),
        Scaling::Dpi(144),
        Scaling::Unknown,
    ] {
        r.world().scaling = scaling;
        assert!(
            r.observe_with(&ObserveRequest::default()).is_ok(),
            "{scaling:?} is served"
        );
    }
}

/// RNF-07, ADR-0031: a refused observation blocks actions on the last snapshot, as any failed
/// observation does (SDD §2.7). A live click on it sends nothing.
#[test]
fn an_action_on_the_last_snapshot_is_refused_after_a_scaling_refusal() {
    let mut r = rig(form());
    r.world().live = true;
    r.set_policy(live_policy());
    let page = r.observe();
    r.world().scaling = Scaling::Dpi(168);
    assert!(r.observe_with(&ObserveRequest::default()).is_err());
    let result = r
        .engine
        .execute_action(&live_click(&page, "r1", ExpectedEffect::None));
    assert_eq!(error_code(&result), Some(ErrorCode::StaleSnapshot));
    assert!(r.world().delivered.is_empty(), "no click");
}

/// RNF-07 / Action path of IT-07 (ADR-0031): a snapshot taken in the profile, then a change
/// of scaling, which starts a new geometry epoch, and no new observation. The live action is
/// stopped by the freshness check (STALE_SNAPSHOT) and sends nothing. This passed before
/// ADR-0031; it is kept as the regression test of that path.
#[test]
fn a_live_action_after_a_scaling_change_is_stale_and_sends_nothing() {
    let mut r = rig(form());
    r.world().live = true;
    r.set_policy(live_policy());
    let page = r.observe();
    {
        let mut w = r.world();
        w.scaling = Scaling::Dpi(168);
        w.epoch = 2;
    }
    let result = r
        .engine
        .execute_action(&live_click(&page, "r1", ExpectedEffect::None));
    assert_eq!(error_code(&result), Some(ErrorCode::StaleSnapshot));
    assert!(r.world().delivered.is_empty(), "no click");
}

/// UT-14 at engine level (OR-19): a failed inference publishes nothing, keeps the changed
/// tiles pending and blocks actions until a consistent observation is committed.
#[test]
fn ut_14_failed_inference_keeps_pending_dirty_and_blocks_actions() {
    let mut r = rig(form());
    let page = r.observe();
    {
        let mut w = r.world();
        w.controls[2].bbox = bx(502.0, 250.0, 582.0, 280.0);
        w.fail_detect = true;
    }
    let err = r.observe_with(&ObserveRequest::default()).unwrap_err();
    assert_eq!(
        (err.code, err.retryable, err.next_step),
        (ErrorCode::InferenceFailed, true, NextStep::ObserveAgain)
    );
    // Moving the button by 2 px changed its left and right edges: two separate tile
    // components (its caption, unchanged, covers the tiles in between).
    let m = r.engine.engine_metrics();
    assert_eq!((m.observations, m.pending_regions), (1, 2));

    let click = Rig::action(&page, "Save", "r1", ActionKind::Click);
    let result = r.engine.execute_action(&click);
    assert_eq!(result.status, ActionStatus::Rejected);
    assert_eq!(error_code(&result), Some(ErrorCode::StaleSnapshot));

    // Every observation is a fresh attempt: it fails again while the detector is down.
    let again = r
        .observe_with(&ObserveRequest {
            limit: 1,
            ..ObserveRequest::default()
        })
        .unwrap_err();
    assert_eq!(again.code, ErrorCode::InferenceFailed);

    // Even when the screen reverts, the pending tiles are analysed again.
    {
        let mut w = r.world();
        w.controls[2].bbox = bx(500.0, 250.0, 580.0, 280.0);
        w.fail_detect = false;
    }
    let before = r.world().detect_calls.len();
    let page = r.observe();
    assert_eq!(r.world().detect_calls.len(), before + 1);
    assert_eq!(page.snapshot_id, "s2");
    assert!(!page.degraded);
    assert_eq!(r.engine.engine_metrics().pending_regions, 0);
    let click = Rig::action(&page, "Save", "r2", ActionKind::Click);
    assert_eq!(
        r.engine.execute_action(&click).status,
        ActionStatus::Simulated
    );
}

#[test]
fn a_cursor_on_a_degraded_snapshot_is_served_as_degraded() {
    let mut world = form();
    world
        .words
        .push(Word::new("Welcome", bx(300.0, 150.0, 380.0, 165.0)));
    let mut r = rig(world);
    let first = r
        .observe_with(&ObserveRequest {
            limit: 2,
            ..ObserveRequest::default()
        })
        .unwrap();
    {
        let mut w = r.world();
        w.controls[2].bbox = bx(502.0, 250.0, 582.0, 280.0);
        w.fail_detect = true;
    }
    assert!(r.observe_with(&ObserveRequest::default()).is_err());
    let second = r
        .observe_with(&ObserveRequest {
            limit: 2,
            cursor: first.next_cursor,
            ..ObserveRequest::default()
        })
        .unwrap();
    assert!(second.degraded);
    assert_eq!(second.snapshot_id, first.snapshot_id);
}

#[test]
fn a_geometry_change_retires_every_track() {
    let mut r = rig(form());
    let before = r.observe();
    r.world().epoch = 2;
    let after = r.observe();
    assert_eq!(after.geometry_epoch, 2);
    assert_eq!(Rig::id_of(&after, "Save").0, "e5");
    let click = Rig::action(&before, "Save", "r1", ActionKind::Click);
    let result = r.engine.execute_action(&click);
    assert_eq!(error_code(&result), Some(ErrorCode::EpochMismatch));
}

// ---- execute_action ----

/// UT-38 at engine level (OR-39): an action on the previous snapshot is rejected after a
/// new observation, although its target still exists.
#[test]
fn ut_38_action_on_previous_snapshot_is_stale_after_a_new_observation() {
    let mut r = rig(form());
    let old = r.observe();
    let new = r.observe();
    assert_eq!(Rig::id_of(&new, "Save"), Rig::id_of(&old, "Save"));
    let result = r
        .engine
        .execute_action(&Rig::action(&old, "Save", "r1", ActionKind::Click));
    assert_eq!(result.status, ActionStatus::Rejected);
    assert!(!result.input_delivered());
    let error = result.error.unwrap();
    assert_eq!(
        (error.code, error.retryable, error.next_step),
        (ErrorCode::StaleSnapshot, false, NextStep::ObserveAgain)
    );
}

/// UT-39 at engine level (OR-37, OR-40): a moved element keeps its ID with revision 2, and
/// an action on revision 1 is stale.
#[test]
fn ut_39_action_on_an_old_revision_is_a_stale_target() {
    let mut r = rig(form());
    let old = r.observe();
    {
        let mut w = r.world();
        w.controls[1].bbox = bx(401.0, 250.0, 481.0, 280.0);
    }
    let new = r.observe();
    assert_eq!(Rig::id_of(&new, "Save"), ("e2".into(), 2));
    let mut stale = Rig::action(&new, "Save", "r1", ActionKind::Click);
    stale.expected_revision = Rig::id_of(&old, "Save").1;
    assert_eq!(
        error_code(&r.engine.execute_action(&stale)),
        Some(ErrorCode::StaleTarget)
    );
}

/// UT-40 at engine level (OR-42).
#[test]
fn ut_40_action_from_another_session_is_rejected() {
    let mut r = rig(form());
    let page = r.observe();
    let mut action = Rig::action(&page, "Save", "r1", ActionKind::Click);
    action.session_id = "other".into();
    assert_eq!(
        error_code(&r.engine.execute_action(&action)),
        Some(ErrorCode::SessionMismatch)
    );
}

/// UT-41 at engine level (OR-47): a retired ID is not found, and is never reused.
#[test]
fn ut_41_retired_or_unknown_target_is_not_found() {
    let mut r = rig(form());
    let old = r.observe();
    let (cancel, _) = Rig::id_of(&old, "Cancel");
    {
        let mut w = r.world();
        w.controls.pop();
        w.words.pop();
    }
    let new = r.observe();
    assert_eq!(new.total_elements, 2);
    let mut action = Rig::action(&new, "Save", "r1", ActionKind::Click);
    action.target_id = cancel;
    assert_eq!(
        error_code(&r.engine.execute_action(&action)),
        Some(ErrorCode::TargetNotFound)
    );
    action.request_id = "r2".into();
    action.target_id = "nonsense".into();
    assert_eq!(
        error_code(&r.engine.execute_action(&action)),
        Some(ErrorCode::TargetNotFound)
    );
}

/// UT-42 at engine level (OR-43): a dry run is `simulated`, never delivered, even when
/// the policy and the actuator would allow live input.
#[test]
fn ut_42_dry_run_never_delivers() {
    let mut r = rig(form());
    r.world().live = true;
    r.set_policy(live_policy());
    let page = r.observe();
    for (i, action) in [
        ActionKind::Click,
        ActionKind::Scroll {
            direction: ScrollDirection::Down,
            steps: 3,
        },
    ]
    .into_iter()
    .enumerate()
    {
        let result = r
            .engine
            .execute_action(&Rig::action(&page, "Save", &format!("r{i}"), action));
        assert_eq!(result.status, ActionStatus::Simulated);
        assert!(!result.input_delivered() && !result.verified());
        assert_eq!((result.error, result.observed_effect), (None, None));
    }
    let typed = Rig::action(&page, "Name", "r9", ActionKind::Type { text: "x".into() });
    assert_eq!(
        r.engine.execute_action(&typed).status,
        ActionStatus::Simulated
    );
    assert_eq!(r.world().delivered.len(), 0);
    let m = r.engine.engine_metrics();
    assert_eq!((m.delivered_actions, m.rejected_actions), (0, 0));
}

/// UT-43 at engine level (OR-44): live input is denied unless the operator's policy
/// enables it, the operator has not stopped the engine and a live actuator exists. The
/// agent has no way to change that.
#[test]
fn ut_43_live_input_is_denied_without_policy_and_live_actuator() {
    let mut r = rig(form());
    let page = r.observe();
    let live = |id: &str| ActionRequest {
        dry_run: false,
        ..Rig::action(&page, "Save", id, ActionKind::Click)
    };
    let setups = [
        (true, LocalPolicy::default()),
        (false, live_policy()),
        (
            true,
            LocalPolicy {
                stopped: true,
                ..live_policy()
            },
        ),
    ];
    for (i, (is_live, policy)) in setups.into_iter().enumerate() {
        r.world().live = is_live;
        r.set_policy(policy);
        let result = r.engine.execute_action(&live(&format!("r{i}")));
        assert_eq!(result.status, ActionStatus::Rejected);
        let error = result.error.unwrap();
        assert_eq!(
            (error.code, error.retryable, error.next_step),
            (ErrorCode::PolicyDenied, false, NextStep::OperatorReview)
        );
    }
    assert_eq!(r.world().delivered.len(), 0);
    assert_eq!(r.engine.engine_metrics().rejected_actions, 3);
}

#[test]
fn type_needs_an_input_field() {
    let mut r = rig(form());
    let page = r.observe();
    let on_button = Rig::action(&page, "Save", "r1", ActionKind::Type { text: "x".into() });
    let result = r.engine.execute_action(&on_button);
    assert_eq!(error_code(&result), Some(ErrorCode::NotActionable));
}

#[test]
fn out_of_contract_arguments_are_rejected_before_the_journal() {
    let mut r = rig(form());
    let page = r.observe();
    let long = Rig::action(
        &page,
        "Name",
        "r1",
        ActionKind::Type {
            text: "x".repeat(2049),
        },
    );
    assert_eq!(
        error_code(&r.engine.execute_action(&long)),
        Some(ErrorCode::LimitExceeded)
    );
    let ok = Rig::action(&page, "Name", "r1", ActionKind::Type { text: "x".into() });
    assert_eq!(r.engine.execute_action(&ok).status, ActionStatus::Simulated);
    let scroll = Rig::action(
        &page,
        "Save",
        "r2",
        ActionKind::Scroll {
            direction: ScrollDirection::Up,
            steps: 6,
        },
    );
    assert_eq!(
        error_code(&r.engine.execute_action(&scroll)),
        Some(ErrorCode::LimitExceeded)
    );
}

#[test]
fn live_input_is_delivered_at_the_target_centre_and_never_claims_an_effect() {
    let mut r = rig(form());
    r.world().live = true;
    r.set_policy(live_policy());
    let page = r.observe();
    let mut click = Rig::action(&page, "Save", "r1", ActionKind::Click);
    click.dry_run = false;
    let result = r.engine.execute_action(&click);
    assert_eq!(result.status, ActionStatus::InputDelivered);
    assert!(result.input_delivered() && !result.verified());
    assert_eq!((result.error, result.observed_effect), (None, None));
    let delivered = r.world().delivered.clone();
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].point(), (440.0, 265.0));
    assert_eq!(delivered[0].kind(), &ActionKind::Click);
    assert_eq!(
        delivered[0].target_id().to_string(),
        Rig::id_of(&page, "Save").0
    );
    let m = r.engine.engine_metrics();
    assert_eq!((m.mode, m.delivered_actions), (EngineMode::Native, 1));
}

#[test]
fn a_visual_change_after_delivery_is_an_observed_effect() {
    let mut r = rig(form());
    {
        let mut w = r.world();
        w.live = true;
        w.react_to_input = true;
    }
    r.set_policy(live_policy());
    let page = r.observe();
    let mut click = Rig::action(&page, "Save", "r1", ActionKind::Click);
    click.dry_run = false;
    click.expected_effect = ExpectedEffect::VisualChange;
    let result = r.engine.execute_action(&click);
    assert_eq!(result.status, ActionStatus::EffectObserved);
    assert!(result.input_delivered() && result.verified());
    assert_eq!(result.observed_effect, Some(ObservedEffect::VisualChange));
    assert_eq!(
        r.engine.engine_metrics().observations,
        1,
        "verification publishes nothing"
    );
}

#[test]
fn unverifiable_or_partial_delivery_is_indeterminate_and_never_retried() {
    let mut r = rig(form());
    r.world().live = true;
    r.set_policy(live_policy());
    // Every delivery spends its snapshot, so each attempt observes first.
    let live = |r: &mut Rig, id: &str, effect| {
        let page = r.observe();
        r.engine.execute_action(&live_click(&page, id, effect))
    };

    // No visual change although one was expected: the input itself was delivered.
    let result = live(&mut r, "r1", ExpectedEffect::VisualChange);
    assert_eq!(result.status, ActionStatus::Indeterminate);
    assert!(result.input_delivered() && !result.verified());
    // An effect this engine cannot check yet.
    let result = live(&mut r, "r2", ExpectedEffect::FocusChanged);
    assert_eq!(result.status, ActionStatus::Indeterminate);
    assert!(result.input_delivered() && !result.verified());
    let error = result.error.unwrap();
    assert_eq!(
        (error.code, error.retryable, error.next_step),
        (
            ErrorCode::IndeterminateEffect,
            false,
            NextStep::ReconcileEffect
        )
    );
    assert_eq!(result.observed_effect, Some(ObservedEffect::Unknown));

    // The OS took fewer events than were sent.
    r.world().receipt = Ok(DeliveryReceipt {
        submitted: 2,
        inserted: 1,
    });
    let result = live(&mut r, "r3", ExpectedEffect::None);
    assert_eq!(result.status, ActionStatus::Indeterminate);
    assert!(!result.input_delivered());
    // The actuator failed outright.
    r.world().receipt = Err(());
    let result = live(&mut r, "r4", ExpectedEffect::None);
    assert_eq!(result.status, ActionStatus::Indeterminate);
    assert!(!result.input_delivered());

    assert_eq!(r.world().delivered.len(), 4, "one attempt each, no retries");
    // Only the two actions the actuator reported delivered count as delivered.
    let m = r.engine.engine_metrics();
    assert_eq!((m.delivered_actions, m.rejected_actions), (2, 0));
}

#[test]
fn an_unverified_effect_still_reports_the_delivered_input() {
    // Found in the S3 supervised runs: a live click the OS accepted, whose visual change
    // the engine's capture right after delivery did not see yet, was reported as
    // `input_delivered: false` and left `delivered_actions` at 0.
    let mut r = rig(form());
    r.world().live = true;
    r.set_policy(live_policy());
    let page = r.observe();
    let result = r
        .engine
        .execute_action(&live_click(&page, "r1", ExpectedEffect::VisualChange));
    assert_eq!(result.status, ActionStatus::Indeterminate);
    assert!(
        result.input_delivered(),
        "the actuator reported the click delivered"
    );
    assert!(!result.verified());
    assert_eq!(result.observed_effect, Some(ObservedEffect::Unknown));
    assert_eq!(r.engine.engine_metrics().delivered_actions, 1);
    // The replay is the stored report: same flags, no new delivery, no new count.
    let replay = r
        .engine
        .execute_action(&live_click(&page, "r1", ExpectedEffect::VisualChange));
    assert_eq!(replay, result);
    assert_eq!(r.world().delivered.len(), 1);
    assert_eq!(r.engine.engine_metrics().delivered_actions, 1);
}

/// Two agents share one engine and act in a generated order, each on the last page it
/// received. Whatever the order, a snapshot authorises at most one delivery: a click that
/// cites a snapshot on which input was already delivered, or one that a later observation
/// replaced, is refused with `STALE_SNAPSHOT` and sends nothing. The engine has no notion of
/// an agent, so this is a property of its single snapshot counter, and the one a design for
/// several agents would rest on.
#[test]
fn two_agents_on_one_engine_never_deliver_twice_on_one_snapshot() {
    let mut r = rig(form());
    r.world().live = true;
    r.set_policy(live_policy());
    let mut state = 0x2026_1122_u64;
    let mut draw = move |n: u64| {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (state >> 33) % n
    };
    let mut pages: [Option<ObservePage>; 2] = [None, None];
    let mut used = std::collections::BTreeSet::new();
    let (mut delivered, mut refused) = (0_usize, 0_usize);
    for step in 0..600 {
        let agent = usize::from(draw(2) == 1);
        if pages[agent].is_none() || draw(3) == 0 {
            pages[agent] = Some(r.observe());
            continue;
        }
        let page = pages[agent].as_ref().unwrap();
        let request_id = format!("a{agent}-{step}");
        let result = r
            .engine
            .execute_action(&live_click(page, &request_id, ExpectedEffect::None));
        if result.input_delivered() {
            delivered += 1;
            assert!(
                used.insert(page.snapshot_id.clone()),
                "step {step}: a second delivery on {}",
                page.snapshot_id
            );
        } else {
            refused += 1;
            assert_eq!(
                (result.status, error_code(&result)),
                (ActionStatus::Rejected, Some(ErrorCode::StaleSnapshot)),
                "step {step}"
            );
        }
        assert_eq!(
            r.world().delivered.len(),
            delivered,
            "step {step}: the input events are not the deliveries"
        );
    }
    assert!(
        delivered > 60 && refused > 60,
        "the order must exercise both outcomes: {delivered} delivered, {refused} refused"
    );
}

/// A live click on the Save button of `page`, expecting `effect`.
fn live_click(page: &ObservePage, request_id: &str, effect: ExpectedEffect) -> ActionRequest {
    ActionRequest {
        dry_run: false,
        expected_effect: effect,
        ..Rig::action(page, "Save", request_id, ActionKind::Click)
    }
}

fn assert_policy_denied(result: &ActionResult, message: &str) {
    assert_eq!(result.status, ActionStatus::Rejected);
    let error = result.error.as_ref().unwrap();
    assert_eq!(
        (error.code, error.retryable, error.next_step),
        (ErrorCode::PolicyDenied, false, NextStep::OperatorReview)
    );
    assert_eq!(error.message, message);
}

#[test]
fn live_input_is_denied_when_no_application_is_allowlisted() {
    let mut r = rig(form());
    r.world().live = true;
    r.set_policy(LocalPolicy {
        allowed_applications: Vec::new(),
        ..live_policy()
    });
    let page = r.observe();
    let result = r
        .engine
        .execute_action(&live_click(&page, "r1", ExpectedEffect::None));
    assert_policy_denied(&result, "no application is on the local allowlist");
    assert_eq!(r.world().delivered.len(), 0);
}

#[test]
fn live_input_is_denied_when_the_foreground_application_is_unknown() {
    let mut r = rig(form());
    r.world().live = true;
    r.set_policy(live_policy());
    let page = r.observe();
    // The actuator cannot attest the foreground application.
    r.world().foreground = None;
    let result = r
        .engine
        .execute_action(&live_click(&page, "r1", ExpectedEffect::None));
    assert_policy_denied(
        &result,
        "foreground application is not on the local allowlist",
    );
    // It can, but the application is not on the list.
    r.world().foreground = Some("other-app".into());
    let result = r
        .engine
        .execute_action(&live_click(&page, "r2", ExpectedEffect::None));
    assert_policy_denied(
        &result,
        "foreground application is not on the local allowlist",
    );
    assert_eq!(r.world().delivered.len(), 0);
    // On the list: delivered.
    r.world().foreground = Some(APP.into());
    let result = r
        .engine
        .execute_action(&live_click(&page, "r3", ExpectedEffect::None));
    assert_eq!(result.status, ActionStatus::InputDelivered);
}

fn stopped() -> LocalPolicy {
    LocalPolicy {
        stopped: true,
        ..live_policy()
    }
}

const STOPPED: &str = "the operator stopped live input; nothing was delivered";

/// SEC-02 at engine level: the stop is read again right before delivery, after the
/// freshness capture, so a stop that arrives while the engine works sends nothing.
#[test]
fn an_operator_stop_right_before_delivery_sends_nothing() {
    let mut r = rig(form());
    r.world().live = true;
    r.set_policy(live_policy());
    let page = r.observe();
    r.world().events.clear();
    // The gate reads the live policy; the operator stops before the last look.
    r.script_policy([live_policy(), stopped()]);
    let result = r
        .engine
        .execute_action(&live_click(&page, "r1", ExpectedEffect::None));
    assert_policy_denied(&result, STOPPED);
    assert_eq!(r.world().events, ["foreground", "capture"], "no delivery");
    // Nothing was delivered, so the snapshot is not spent: once the operator clears the
    // stop, a new request on the same observation goes through.
    let result = r
        .engine
        .execute_action(&live_click(&page, "r2", ExpectedEffect::None));
    assert_eq!(result.status, ActionStatus::InputDelivered);
    assert_eq!(r.world().delivered.len(), 1);
}

/// SEC-02 / BDD-32 at engine level: after the stop, new actions are refused without
/// events, and what was delivered before keeps the status it was reported with.
#[test]
fn an_operator_stop_refuses_new_input_and_keeps_what_was_delivered() {
    let mut r = rig(form());
    r.world().live = true;
    r.set_policy(live_policy());
    let first_page = r.observe();
    let first = r
        .engine
        .execute_action(&live_click(&first_page, "r1", ExpectedEffect::None));
    assert_eq!(first.status, ActionStatus::InputDelivered);

    r.set_policy(stopped());
    let page = r.observe();
    r.world().events.clear();
    let result = r
        .engine
        .execute_action(&live_click(&page, "r2", ExpectedEffect::None));
    assert_policy_denied(&result, STOPPED);
    assert!(r.world().events.is_empty(), "refused before any capture");
    // No rollback and no rewrite: the delivered action is still reported as delivered.
    assert_eq!(
        r.engine
            .execute_action(&live_click(&first_page, "r1", ExpectedEffect::None)),
        first
    );
    // A dry run sends no events, so the stop does not change it.
    let dry = r
        .engine
        .execute_action(&Rig::action(&page, "Save", "r3", ActionKind::Click));
    assert_eq!(dry.status, ActionStatus::Simulated);
    assert_eq!(r.world().delivered.len(), 1);
    let m = r.engine.engine_metrics();
    assert_eq!((m.delivered_actions, m.rejected_actions), (1, 1));
}

/// SEC-05 / BDD-28 at engine level: the foreground application is attested at the gate
/// and again right before delivery; a change in between sends nothing.
#[test]
fn a_foreground_change_right_before_delivery_sends_nothing() {
    let mut r = rig(form());
    r.world().live = true;
    r.set_policy(live_policy());
    let page = r.observe();
    let typing = |id: &str| ActionRequest {
        dry_run: false,
        ..Rig::action(
            &page,
            "Name",
            id,
            ActionKind::Type {
                text: "secret".into(),
            },
        )
    };
    for (i, thief) in [Some("other-app".to_owned()), None].into_iter().enumerate() {
        r.world().foreground_script = VecDeque::from([Some(APP.to_owned()), thief]);
        let result = r.engine.execute_action(&typing(&format!("t{i}")));
        assert_policy_denied(
            &result,
            "the foreground application changed after it was checked; nothing was delivered",
        );
    }
    assert!(r.world().delivered.is_empty(), "no keystroke");
    // The operator narrowing the allowlist meanwhile is honoured too.
    r.script_policy([
        live_policy(),
        LocalPolicy {
            allowed_applications: vec!["another-app".into()],
            ..live_policy()
        },
    ]);
    let result = r.engine.execute_action(&typing("t2"));
    assert_policy_denied(
        &result,
        "foreground application is not on the local allowlist",
    );
    // And withdrawn consent.
    r.script_policy([
        live_policy(),
        LocalPolicy {
            actuation_enabled: false,
            ..live_policy()
        },
    ]);
    let result = r.engine.execute_action(&typing("t3"));
    assert_eq!(error_code(&result), Some(ErrorCode::PolicyDenied));
    assert_eq!(r.world().delivered.len(), 0);
    // Nothing changed: delivered.
    let result = r.engine.execute_action(&typing("t4"));
    assert_eq!(result.status, ActionStatus::InputDelivered);
}

#[test]
fn a_change_before_delivery_is_not_an_observed_effect() {
    let mut r = rig(form());
    r.world().live = true;
    r.set_policy(live_policy());
    let page = r.observe();
    // Something unrelated to the action changes the screen after the observation.
    r.world().reactions = 1;
    let result = r
        .engine
        .execute_action(&live_click(&page, "r1", ExpectedEffect::VisualChange));
    assert_eq!(result.status, ActionStatus::Rejected);
    let error = result.error.unwrap();
    assert_eq!(
        (error.code, error.next_step),
        (ErrorCode::StaleSnapshot, NextStep::ObserveAgain)
    );
    assert!(r.world().delivered.is_empty(), "nothing delivered");
    assert_eq!(r.engine.engine_metrics().delivered_actions, 0);
}

#[test]
fn visual_change_is_measured_against_the_pre_delivery_frame() {
    let mut r = rig(form());
    {
        let mut w = r.world();
        w.live = true;
        w.react_to_input = true;
    }
    r.set_policy(live_policy());
    let page = r.observe();
    r.world().events.clear();
    let result = r
        .engine
        .execute_action(&live_click(&page, "r1", ExpectedEffect::VisualChange));
    assert_eq!(result.status, ActionStatus::EffectObserved);
    // The gate's attestation, a frame and a last attestation right before delivery, and
    // a frame after it: the effect is the difference between the two frames.
    assert_eq!(
        r.world().events,
        ["foreground", "capture", "foreground", "deliver", "capture"]
    );
}

/// A live form whose UI paints its reaction to input only after `late` more captures.
fn late_redraw_rig(late: u32, config: EngineConfig) -> (Rig, ObservePage) {
    let mut r = rig_with(form(), config);
    {
        let mut w = r.world();
        w.live = true;
        w.react_to_input = true;
        w.redraw_after_captures = late;
    }
    r.set_policy(live_policy());
    let page = r.observe();
    r.world().events.clear();
    (r, page)
}

/// Captures recorded after the delivery, and whether anything but captures followed it.
fn captures_after_delivery(events: &[&str]) -> usize {
    let at = events
        .iter()
        .position(|e| *e == "deliver")
        .expect("a delivery");
    let after = &events[at + 1..];
    assert!(after.iter().all(|e| *e == "capture"), "{events:?}");
    after.len()
}

#[test]
fn visual_change_after_a_redraw_delay_is_observed() {
    // Found in the S3 supervised runs: Notepad drew its menu after the single
    // verification capture, so 4 of 4 delivered clicks were `indeterminate`.
    let (mut r, page) = late_redraw_rig(3, EngineConfig::new(SESSION));
    let start = r.clock.now();
    let result = r
        .engine
        .execute_action(&live_click(&page, "r1", ExpectedEffect::VisualChange));
    assert_eq!(result.status, ActionStatus::EffectObserved);
    assert!(result.input_delivered() && result.verified());
    assert_eq!(result.observed_effect, Some(ObservedEffect::VisualChange));
    // Checks at 0, 50, 100 and 150 ms on the injected clock; the fourth sees the redraw.
    assert_eq!(
        r.clock.now().saturating_sub(start),
        Duration::from_millis(150)
    );
    assert_eq!(captures_after_delivery(&r.world().events), 4);
    assert_eq!(
        r.engine.engine_metrics().observations,
        1,
        "nothing is published"
    );
}

#[test]
fn no_change_within_the_timeout_is_indeterminate() {
    let ms = Duration::from_millis;
    // The redraw would come after the window closes (11 checks at 0..=500 ms).
    let (mut r, page) = late_redraw_rig(11, EngineConfig::new(SESSION));
    let start = r.clock.now();
    let result = r
        .engine
        .execute_action(&live_click(&page, "r1", ExpectedEffect::VisualChange));
    assert_eq!(result.status, ActionStatus::Indeterminate);
    assert!(result.input_delivered() && !result.verified());
    assert_eq!(result.observed_effect, Some(ObservedEffect::Unknown));
    let error = result.error.unwrap();
    assert_eq!(
        (error.code, error.retryable, error.next_step),
        (
            ErrorCode::IndeterminateEffect,
            false,
            NextStep::ReconcileEffect
        )
    );
    assert_eq!(
        r.clock.now().saturating_sub(start),
        VerifyParams::DEFAULT_TIMEOUT
    );
    assert_eq!(captures_after_delivery(&r.world().events), 11);

    // The window and its pace come from the configuration; a poll that does not divide
    // the window ends exactly at its end.
    let config = EngineConfig {
        verify: VerifyParams {
            timeout: ms(100),
            poll: ms(40),
        },
        ..EngineConfig::new(SESSION)
    };
    let (mut r, page) = late_redraw_rig(4, config);
    let start = r.clock.now();
    let result = r
        .engine
        .execute_action(&live_click(&page, "r1", ExpectedEffect::VisualChange));
    assert_eq!(result.status, ActionStatus::Indeterminate);
    assert_eq!(
        r.clock.now().saturating_sub(start),
        ms(100),
        "checks at 0, 40, 80 and 100 ms"
    );
    assert_eq!(captures_after_delivery(&r.world().events), 4);

    // A zero window is the single check right after delivery.
    let config = EngineConfig {
        verify: VerifyParams {
            timeout: Duration::ZERO,
            poll: ms(50),
        },
        ..EngineConfig::new(SESSION)
    };
    let (mut r, page) = late_redraw_rig(1, config);
    let start = r.clock.now();
    let result = r
        .engine
        .execute_action(&live_click(&page, "r1", ExpectedEffect::VisualChange));
    assert_eq!(result.status, ActionStatus::Indeterminate);
    assert_eq!(r.clock.now(), start, "no wait");
    assert_eq!(captures_after_delivery(&r.world().events), 1);
}

#[test]
fn verification_never_resends_input() {
    for late in [0, 3, 50] {
        let (mut r, page) = late_redraw_rig(late, EngineConfig::new(SESSION));
        r.engine
            .execute_action(&live_click(&page, "r1", ExpectedEffect::VisualChange));
        let w = r.world();
        assert_eq!(w.delivered.len(), 1, "late {late}: one delivery");
        assert_eq!(
            w.events.iter().filter(|e| **e == "deliver").count(),
            1,
            "late {late}: {:?}",
            w.events
        );
        // Only captures follow the delivery: no attestation, no second delivery.
        captures_after_delivery(&w.events);
    }
}

#[test]
fn a_second_action_after_delivery_needs_a_new_observation() {
    let mut r = rig(form());
    r.world().live = true;
    r.set_policy(live_policy());
    let page = r.observe();
    let first = r
        .engine
        .execute_action(&live_click(&page, "r1", ExpectedEffect::None));
    assert_eq!(first.status, ActionStatus::InputDelivered);

    // Live or dry run, the delivered input may have changed what the snapshot shows.
    for (id, dry_run) in [("r2", false), ("r3", true)] {
        let request = ActionRequest {
            dry_run,
            ..live_click(&page, id, ExpectedEffect::None)
        };
        let result = r.engine.execute_action(&request);
        assert_eq!(result.status, ActionStatus::Rejected);
        let error = result.error.unwrap();
        assert_eq!(
            (error.code, error.next_step),
            (ErrorCode::StaleSnapshot, NextStep::ObserveAgain)
        );
    }
    assert_eq!(r.world().delivered.len(), 1);
    // A replay still returns the stored result.
    assert_eq!(
        r.engine
            .execute_action(&live_click(&page, "r1", ExpectedEffect::None)),
        first
    );

    // An indeterminate delivery spends the snapshot too.
    let page = r.observe();
    r.world().receipt = Err(());
    let result = r
        .engine
        .execute_action(&live_click(&page, "r4", ExpectedEffect::None));
    assert_eq!(result.status, ActionStatus::Indeterminate);
    let result = r
        .engine
        .execute_action(&Rig::action(&page, "Save", "r5", ActionKind::Click));
    assert_eq!(error_code(&result), Some(ErrorCode::StaleSnapshot));

    let page = r.observe();
    let result = r
        .engine
        .execute_action(&Rig::action(&page, "Save", "r6", ActionKind::Click));
    assert_eq!(result.status, ActionStatus::Simulated);
}

#[test]
fn a_replayed_request_id_returns_the_stored_result_without_new_events() {
    let mut r = rig(form());
    r.world().live = true;
    r.set_policy(live_policy());
    let page = r.observe();
    let typed = ActionRequest {
        dry_run: false,
        ..Rig::action(
            &page,
            "Name",
            "r1",
            ActionKind::Type {
                text: "secret".into(),
            },
        )
    };
    let first = r.engine.execute_action(&typed);
    assert_eq!(first.status, ActionStatus::InputDelivered);
    let metrics = r.engine.engine_metrics();

    // Even after a new observation made the original arguments stale.
    r.observe();
    let replay = r.engine.execute_action(&typed);
    assert_eq!(replay, first);
    assert_eq!(r.world().delivered.len(), 1, "no new input events");
    let after = r.engine.engine_metrics();
    assert_eq!(
        (after.delivered_actions, after.rejected_actions),
        (metrics.delivered_actions, metrics.rejected_actions)
    );
}

#[test]
fn a_reused_request_id_with_other_arguments_is_a_conflict() {
    let mut r = rig(form());
    let page = r.observe();
    let first = Rig::action(&page, "Save", "r1", ActionKind::Click);
    assert_eq!(
        r.engine.execute_action(&first).status,
        ActionStatus::Simulated
    );
    let other = Rig::action(&page, "Cancel", "r1", ActionKind::Click);
    let result = r.engine.execute_action(&other);
    assert_eq!(result.status, ActionStatus::Rejected);
    let error = result.error.unwrap();
    assert_eq!(
        (error.code, error.retryable, error.next_step),
        (ErrorCode::RequestConflict, false, NextStep::OperatorReview)
    );
    // The original stays journaled.
    assert_eq!(
        r.engine.execute_action(&first).status,
        ActionStatus::Simulated
    );
}

#[test]
fn snapshot_ids_that_this_engine_did_not_issue_are_stale() {
    let mut r = rig(form());
    let page = r.observe();
    for bad in ["1", "s01", "S1", "s2"] {
        let mut action = Rig::action(&page, "Save", bad, ActionKind::Click);
        action.snapshot_id = bad.into();
        assert_eq!(
            error_code(&r.engine.execute_action(&action)),
            Some(ErrorCode::StaleSnapshot),
            "{bad}"
        );
    }
}

#[test]
fn an_action_before_any_observation_is_stale() {
    let mut r = rig(form());
    let action = ActionRequest {
        request_id: "r1".into(),
        session_id: SESSION.into(),
        snapshot_id: "s1".into(),
        geometry_epoch: 1,
        target_id: "e1".into(),
        expected_revision: 1,
        action: ActionKind::Click,
        dry_run: true,
        expected_effect: ExpectedEffect::None,
    };
    assert_eq!(
        error_code(&r.engine.execute_action(&action)),
        Some(ErrorCode::StaleSnapshot)
    );
}

// ---- get_engine_metrics ----

#[test]
fn metrics_report_counters_without_inventing_timings() {
    let mut r = rig(form());
    let m = r.engine.engine_metrics();
    assert_eq!(m.mode, EngineMode::Simulation);
    assert_eq!(m.timings_source, TimingsSource::NotMeasured);
    assert_eq!((m.observations, m.pending_regions), (0, 0));
    assert!(!m.models_loaded);
    assert_eq!(r.engine.last_timings(), None);

    r.observe();
    let m = r.engine.engine_metrics();
    assert_eq!(m.timings_source, TimingsSource::RuntimeMonotonic);
    assert_eq!(m.observations, 1);
    assert_eq!(
        r.engine.last_timings(),
        Some(StageTimings {
            response_build: Some(Duration::ZERO),
            ..StageTimings::default()
        })
    );
    assert_eq!(r.engine.session_id(), SESSION);
}

/// A clock that moves one millisecond on every reading, so that a span counts the readings it
/// covers: the commit is timed when it reads the clock after publishing.
#[derive(Debug, Default)]
struct Ticking(Mutex<Duration>);

impl Clock for Ticking {
    fn now(&self) -> Duration {
        let mut now = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let at = *now;
        *now += Duration::from_millis(1);
        at
    }

    fn sleep(&self, _: Duration) {}
}

#[test]
fn the_commit_is_timed_and_total_runs_to_the_published_snapshot() {
    // ADR-0024: `total` ends at the publication, so it contains the commit, and the commit is
    // a span of its own. The page is built after it and is reported by every page of it.
    let mut r = rig(form());
    r.engine.ports.clock = Arc::new(Ticking::default());
    let first = r.observe();
    let t = r.engine.last_timings().unwrap();
    assert!(t.commit > Duration::ZERO, "{t:?}");
    assert!(t.total >= t.track + t.commit, "{t:?}");
    assert!(
        t.response_build.is_some_and(|d| d > Duration::ZERO),
        "{t:?}"
    );
    assert_eq!(
        first.timings, t,
        "the page names the observation that published it"
    );

    let paged = r
        .observe_with(&ObserveRequest {
            limit: 1,
            ..ObserveRequest::default()
        })
        .unwrap();
    let next = r
        .observe_with(&ObserveRequest {
            limit: 1,
            cursor: paged.next_cursor.clone(),
            ..ObserveRequest::default()
        })
        .unwrap();
    assert_eq!(
        next.timings, paged.timings,
        "a cursor page names the same observation"
    );
    assert_eq!(next.plan, paged.plan);
}

#[test]
fn the_plan_says_what_each_observation_processed() {
    let mut r = rig(form());
    let whole = bx(0.0, 0.0, f64::from(W), f64::from(H));

    // The first observation: the whole frame, for want of a committed base.
    r.observe();
    let plan = r.engine.last_plan().unwrap();
    assert_eq!(plan.work, WorkKind::Full);
    assert_eq!(
        plan.full_refresh_reason,
        Some(FullRefreshReason::NoCommittedBase)
    );
    assert_eq!((plan.region_count, plan.region_area_px), (1, whole.area()));
    // The doubles do not count their inferences: not measured, never zero.
    assert_eq!(
        (plan.inference_count, plan.input_shapes.clone()),
        (None, None)
    );
    assert!(!plan.accessibility_truncated);
    assert_eq!((plan.controls_n, plan.words_n), (3, 4));
    assert_eq!(plan.supports_n, plan.controls_n + plan.words_n);

    // Nothing changed: no region, and no detector call at all. An idle observation ran no
    // inference, which is a measurement: zero, not "not measured".
    r.observe();
    let plan = r.engine.last_plan().unwrap();
    assert_eq!(plan.work, WorkKind::Idle);
    assert_eq!((plan.full_refresh_reason, plan.region_count), (None, 0));
    assert_eq!(plan.region_area_px, 0.0);
    assert_eq!(
        (plan.inference_count, plan.input_shapes),
        (Some(0), Some(Vec::new()))
    );

    // One control moved: one region, the one the planner closed around it.
    {
        let mut w = r.world();
        w.controls[2].bbox = bx(502.0, 250.0, 582.0, 280.0);
        w.words[3].bbox = bx(517.0, 258.0, 567.0, 272.0);
    }
    r.observe();
    let plan = r.engine.last_plan().unwrap();
    assert_eq!(plan.work, WorkKind::Regions);
    assert_eq!(plan.full_refresh_reason, None);
    assert_eq!(plan.region_count, 1);
    assert_eq!(plan.region_area_px, bx(400.0, 160.0, 640.0, 320.0).area());
    assert_eq!(plan.inference_count, None);
}

#[test]
fn an_idle_observation_records_its_region_area_as_a_positive_zero() {
    // The sum of no areas is `-0.0` in Rust, which `0.0 == -0.0` hides and the research
    // record wrote out as `-0.0`.
    let mut r = rig(form());
    r.observe();
    r.observe();
    let plan = r.engine.last_plan().unwrap();
    assert_eq!(plan.work, WorkKind::Idle);
    assert_eq!(plan.region_area_px, 0.0);
    assert!(
        plan.region_area_px.is_sign_positive(),
        "an idle observation has an area of +0.0, not -0.0"
    );
}

#[test]
fn the_experimental_baseline_processes_the_whole_frame_on_every_observation() {
    // B0 (ADR-0024): the same planner forced to the whole frame. Without the switch, the same
    // screens plan one region, or nothing (the test above).
    let whole = bx(0.0, 0.0, f64::from(W), f64::from(H));
    let config = EngineConfig {
        plan: PlanParams {
            experimental_full_frame: true,
            ..PlanParams::default()
        },
        ..EngineConfig::new(SESSION)
    };
    let mut r = rig_with(form(), config);
    r.observe();
    r.observe();
    let plan = r.engine.last_plan().unwrap();
    assert_eq!(plan.work, WorkKind::Full);
    assert_eq!(
        plan.full_refresh_reason,
        Some(FullRefreshReason::ExperimentalBaseline)
    );
    assert_eq!(r.world().detect_calls.last(), Some(&vec![whole]));

    {
        let mut w = r.world();
        w.controls[2].bbox = bx(502.0, 250.0, 582.0, 280.0);
        w.words[3].bbox = bx(517.0, 258.0, 567.0, 272.0);
    }
    r.observe();
    let plan = r.engine.last_plan().unwrap();
    assert_eq!(
        plan.full_refresh_reason,
        Some(FullRefreshReason::ExperimentalBaseline)
    );
    assert_eq!(r.world().detect_calls.last(), Some(&vec![whole]));
    assert_eq!(
        r.world().detect_calls.len(),
        3,
        "one inference pass per observation"
    );
}

/// INC-07 (ADR-0030): two moved controls plan two regions, which would cost two detector
/// inferences; under the adaptive rule the engine takes the full refresh (one inference of the
/// whole frame) and says why. Without the rule the same screens stay regional.
#[test]
fn inc_07_two_regions_cost_one_whole_frame_inference_under_the_adaptive_rule() {
    let whole = bx(0.0, 0.0, f64::from(W), f64::from(H));
    let move_two = |r: &mut Rig| {
        let mut w = r.world();
        w.controls[0].bbox = bx(102.0, 40.0, 302.0, 70.0);
        w.controls[2].bbox = bx(502.0, 250.0, 582.0, 280.0);
    };

    // The 640x320 fixture is small: widen the area budget so two regions stay regional.
    let regional = EngineConfig {
        plan: PlanParams {
            max_area_fraction: 0.9,
            ..PlanParams::default()
        },
        ..EngineConfig::new(SESSION)
    };
    let mut r = rig_with(form(), regional);
    r.observe();
    move_two(&mut r);
    r.observe();
    let plan = r.engine.last_plan().unwrap();
    assert_eq!(
        (plan.work, plan.region_count, plan.full_refresh_reason),
        (WorkKind::Regions, 2, None)
    );
    assert_eq!(r.world().detect_calls.last().map(Vec::len), Some(2));

    let adaptive = EngineConfig {
        plan: PlanParams {
            adaptive_min_regions: 2,
            max_area_fraction: 0.9,
            ..PlanParams::default()
        },
        ..EngineConfig::new(SESSION)
    };
    let mut r = rig_with(form(), adaptive);
    r.observe();
    move_two(&mut r);
    r.observe();
    let plan = r.engine.last_plan().unwrap();
    assert_eq!(plan.work, WorkKind::Full);
    assert_eq!(
        plan.full_refresh_reason,
        Some(FullRefreshReason::AdaptiveCost)
    );
    assert_eq!(r.world().detect_calls.last(), Some(&vec![whole]));
    assert_eq!(
        (plan.controls_n, plan.words_n),
        (3, 4),
        "the whole frame loses no element"
    );

    // One moved control is still one region: the rule only fires from two.
    {
        let mut w = r.world();
        w.controls[2].bbox = bx(504.0, 250.0, 584.0, 280.0);
    }
    r.observe();
    let plan = r.engine.last_plan().unwrap();
    assert_eq!((plan.work, plan.region_count), (WorkKind::Regions, 1));
}

#[test]
fn identical_runs_produce_identical_pages() {
    let run = || {
        let mut r = rig(form());
        let a = r.observe();
        r.world().controls[1].bbox = bx(401.0, 250.0, 481.0, 280.0);
        let b = r.observe();
        (a, b)
    };
    assert_eq!(run(), run());
}

// ---- deletion of the engine's state (SEC-07, chapter 08 §8.4) ----

/// The number of a snapshot identifier `s<n>`.
fn snapshot_number(page: &ObservePage) -> u64 {
    page.snapshot_id
        .strip_prefix('s')
        .and_then(|n| n.parse().ok())
        .expect("a snapshot identifier of this engine")
}

#[test]
fn sec_07_purge_deletes_the_snapshot_and_refuses_actions_and_cursors() {
    let mut r = rig(form());
    let page = r
        .observe_with(&ObserveRequest {
            limit: 1,
            ..ObserveRequest::default()
        })
        .unwrap();
    let cursor = page.next_cursor.clone().expect("truncated");
    let label = page.elements[0].label.clone();
    assert!(r.engine.last_timings().is_some());
    assert!(r.engine.last_plan().is_some());

    r.engine.purge();

    let refused = r
        .engine
        .execute_action(&Rig::action(&page, &label, "r1", ActionKind::Click));
    assert_eq!(error_code(&refused), Some(ErrorCode::StaleSnapshot));
    assert!(!refused.input_delivered());
    let next = ObserveRequest {
        limit: 1,
        cursor: Some(cursor),
        ..ObserveRequest::default()
    };
    assert_eq!(
        r.observe_with(&next).unwrap_err().code,
        ErrorCode::StaleSnapshot
    );
    assert!(r.engine.last_timings().is_none());
    assert!(r.engine.last_plan().is_none());
    assert!(r.engine.accessibility_complete().is_none());
    assert_eq!(r.engine.engine_metrics().pending_regions, 0);
}

#[test]
fn sec_07_purge_never_issues_a_target_or_snapshot_identifier_twice() {
    let mut r = rig(form());
    let before = r.observe();
    let old_ids: Vec<String> = before
        .elements
        .iter()
        .map(|e| e.target_id.to_string())
        .collect();

    r.engine.purge();
    let after = r.observe();

    assert_eq!(after.elements.len(), before.elements.len());
    for element in &after.elements {
        let id = element.target_id.to_string();
        assert!(!old_ids.contains(&id), "{id} was issued before the purge");
    }
    assert!(snapshot_number(&after) > snapshot_number(&before));
    assert_eq!(r.engine.engine_metrics().observations, 2);
}

#[test]
fn sec_07_a_request_from_before_a_purge_delivers_nothing_again() {
    let mut r = rig(form());
    r.world().live = true;
    r.set_policy(live_policy());
    let page = r.observe();
    let mut click = Rig::action(&page, "Save", "r1", ActionKind::Click);
    click.dry_run = false;
    assert!(r.engine.execute_action(&click).input_delivered());

    r.engine.purge();
    // The journal is gone, so the replay meets the gate: nothing is published, so nothing is
    // sent.
    let replay = r.engine.execute_action(&click);
    assert_eq!(error_code(&replay), Some(ErrorCode::StaleSnapshot));
    assert!(!replay.input_delivered());

    // After a new observation the old snapshot identifier is still refused.
    r.observe();
    let stale = r.engine.execute_action(&click);
    assert_eq!(error_code(&stale), Some(ErrorCode::StaleSnapshot));
    assert_eq!(r.world().delivered.len(), 1);
    assert_eq!(r.engine.engine_metrics().delivered_actions, 1);
}

// ---- Algorithm 3A in the observation ----

mod icons {
    use ommatix_domain::appearance::{
        CachePolicy, DESCRIPTOR_VERSION, GRID_LEN, IconCache, Prototype, PrototypeSource,
        gradient_descriptor,
    };
    use ommatix_domain::fusion::FusedControl;

    use super::*;
    use crate::contract::ElementView;
    use crate::engine::icons::{IconLabel, Scope, grey_grid, resolve};

    const TAU: u8 = 3;
    const ICON: (f64, f64) = (200.0, 150.0);

    /// A pseudo-random 9×8 grid with almost every gradient valid, different per seed.
    fn grid(seed: u32) -> Vec<u8> {
        let mut state = seed.wrapping_mul(2_654_435_761).wrapping_add(1);
        (0..GRID_LEN)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (state >> 24) as u8
            })
            .collect()
    }

    fn icon_box() -> BBox {
        bx(ICON.0, ICON.1, ICON.0 + 18.0, ICON.1 + 16.0)
    }

    /// The form plus a text-less icon button painted with `texture` (flat without one).
    fn icon_world(texture: Option<Vec<u8>>, actionability: Actionability) -> World {
        let mut world = form();
        world.controls.push(Control {
            bbox: icon_box(),
            role: Role::IconButton,
            affordance: Affordance {
                actionability,
                ..confirmed()
            },
        });
        world.textures = texture.map(|t| (icon_box(), t)).into_iter().collect();
        world
    }

    fn prototype(label: &str, context: &str, gray: &[u8]) -> Prototype {
        Prototype {
            label: label.into(),
            context: context.into(),
            descriptor_version: DESCRIPTOR_VERSION,
            descriptor: gradient_descriptor(gray, TAU).unwrap(),
            source: PrototypeSource::Curated,
        }
    }

    fn config(context: &str, prototypes: Vec<Prototype>) -> EngineConfig {
        let mut cache = IconCache::new();
        for p in prototypes {
            cache.insert(p);
        }
        EngineConfig {
            icons: Some(IconResolverConfig {
                cache,
                policy: CachePolicy::new(0.1, 0.1).unwrap(),
                tau: TAU,
                context: context.into(),
            }),
            ..EngineConfig::new(SESSION)
        }
    }

    fn icon_element(page: &ObservePage) -> &ElementView {
        page.elements
            .iter()
            .find(|e| e.role == Role::IconButton)
            .expect("the icon button is published")
    }

    fn label_of(page: &ObservePage) -> (&str, LabelSource) {
        let e = icon_element(page);
        (e.label.as_str(), e.label_source)
    }

    #[test]
    fn rnf_06_icon_resolver_replaces_labels_and_keeps_prototypes_under_churn() {
        let mut r = rig_with(
            icon_world(Some(grid(1)), Actionability::Confirmed),
            config(APP, vec![prototype("Settings", APP, &grid(1))]),
        );
        r.engine.config.concurrent_stages = false;
        for i in 0..1000 {
            {
                let mut w = r.world();
                let x = f64::from(i % 2 * 64);
                let b = bx(x, 0.0, x + 18.0, 16.0);
                w.controls = if i % 3 == 0 {
                    vec![]
                } else {
                    vec![Control {
                        bbox: b,
                        role: Role::IconButton,
                        affordance: confirmed(),
                    }]
                };
                w.words.clear();
                w.textures = vec![(b, grid(1))];
                w.events.clear();
                w.detect_calls.clear();
                w.access_calls.clear();
            }
            r.observe();
            let sizes = r.engine.retained_state_sizes();
            assert_eq!(sizes["icon_prototypes"], 1);
            assert_eq!(sizes["icon_labels"], usize::from(i % 3 != 0));
            r.clock.advance(Duration::from_millis(1));
        }
    }

    #[test]
    fn the_crop_is_resampled_to_the_descriptor_grid() {
        let world = icon_world(Some(grid(1)), Actionability::Confirmed);
        let frame = render(&world);
        assert_eq!(grey_grid(&frame, &icon_box()).unwrap().to_vec(), grid(1));
        // Colour goes through the BT.601 luma: pure red, green and blue.
        let mut px = vec![0u8; 4 * 3];
        px[2] = 255;
        px[5] = 255;
        px[8] = 255;
        let frame = BgraFrame::new(3, 1, 12, 1, px).unwrap();
        let g = grey_grid(&frame, &bx(0.0, 0.0, 3.0, 1.0)).unwrap();
        assert_eq!((g[0], g[3], g[6]), (76, 150, 29));
    }

    /// The calibration tooling normalises a crop with the public `ommatix_application::
    /// grey_grid`: it is the crop the observation labels with, not a copy of it. A prototype
    /// built from the public function's grid labels the icon in a real observation.
    #[test]
    fn the_public_grey_grid_is_the_crop_the_observation_labels_with() {
        let world = icon_world(Some(grid(7)), Actionability::Confirmed);
        let frame = render(&world);
        let public = crate::grey_grid(&frame, &icon_box()).unwrap();
        assert_eq!(public, grey_grid(&frame, &icon_box()).unwrap());
        assert_eq!(public.to_vec(), grid(7));
        let mut r = rig_with(
            icon_world(Some(grid(7)), Actionability::Confirmed),
            config(APP, vec![prototype("Probe", APP, &public)]),
        );
        assert_eq!(label_of(&r.observe()), ("Probe", LabelSource::CuratedIcon));
        // A crop wholly outside the frame is None, as inside.
        assert_eq!(
            crate::grey_grid(&frame, &bx(5000.0, 5000.0, 5010.0, 5010.0)),
            None
        );
    }

    #[test]
    fn a_curated_icon_in_the_configured_context_is_labelled_curated_icon() {
        let mut r = rig_with(
            icon_world(Some(grid(1)), Actionability::Confirmed),
            config(APP, vec![prototype("Settings", APP, &grid(1))]),
        );
        let page = r.observe();
        assert_eq!(label_of(&page), ("Settings", LabelSource::CuratedIcon));
        // The OCR labels of the form are untouched.
        let save = page.elements.iter().find(|e| e.label == "Save").unwrap();
        assert_eq!(save.label_source, LabelSource::Ocr);
    }

    #[test]
    fn the_same_icon_in_another_context_stays_unknown() {
        let mut r = rig_with(
            icon_world(Some(grid(1)), Actionability::Confirmed),
            config("another-app", vec![prototype("Settings", APP, &grid(1))]),
        );
        assert_eq!(label_of(&r.observe()), ("", LabelSource::Unknown));
    }

    #[test]
    fn a_flat_icon_stays_unknown() {
        let mut r = rig_with(
            icon_world(None, Actionability::Confirmed),
            config(APP, vec![prototype("Settings", APP, &grid(1))]),
        );
        assert_eq!(label_of(&r.observe()), ("", LabelSource::Unknown));
    }

    #[test]
    fn an_icon_far_from_every_prototype_stays_unknown() {
        let mut r = rig_with(
            icon_world(Some(grid(5)), Actionability::Confirmed),
            config(APP, vec![prototype("Settings", APP, &grid(1))]),
        );
        assert_eq!(label_of(&r.observe()), ("", LabelSource::Unknown));
    }

    #[test]
    fn two_indistinguishable_prototypes_leave_the_icon_unknown() {
        let mut r = rig_with(
            icon_world(Some(grid(1)), Actionability::Confirmed),
            config(
                APP,
                vec![
                    prototype("Settings", APP, &grid(1)),
                    prototype("Delete", APP, &grid(1)),
                ],
            ),
        );
        assert_eq!(label_of(&r.observe()), ("", LabelSource::Unknown));
    }

    #[test]
    fn without_a_resolver_icons_stay_unknown() {
        let mut r = rig(icon_world(Some(grid(1)), Actionability::Confirmed));
        assert_eq!(label_of(&r.observe()), ("", LabelSource::Unknown));
    }

    #[test]
    fn an_icon_label_never_makes_an_element_actionable() {
        let mut r = rig_with(
            icon_world(Some(grid(1)), Actionability::Unknown),
            config(APP, vec![prototype("Settings", APP, &grid(1))]),
        );
        let page = r.observe();
        let e = icon_element(&page);
        assert_eq!(e.label_source, LabelSource::CuratedIcon);
        assert_eq!(e.actionability, Actionability::Unknown);
        let result =
            r.engine
                .execute_action(&Rig::action(&page, "Settings", "r-icon", ActionKind::Click));
        assert_eq!(error_code(&result), Some(ErrorCode::NotActionable));
    }

    #[test]
    fn an_icon_changed_inside_a_planned_region_is_resolved_again() {
        let mut r = rig_with(
            icon_world(Some(grid(1)), Actionability::Confirmed),
            config(APP, vec![prototype("Settings", APP, &grid(1))]),
        );
        let first = r.observe();
        let settings = icon_element(&first).target_id.to_string();
        // A change elsewhere keeps the label and the element.
        r.world().controls[2].bbox = bx(502.0, 250.0, 582.0, 280.0);
        let page = r.observe();
        assert_eq!(label_of(&page), ("Settings", LabelSource::CuratedIcon));
        assert_eq!(icon_element(&page).target_id.to_string(), settings);
        // The icon itself turns into another appearance: its region is planned, the old
        // label is dropped and nothing is guessed.
        r.world().textures[0].1 = grid(5);
        let page = r.observe();
        assert_eq!(label_of(&page), ("", LabelSource::Unknown));
    }

    #[test]
    fn controls_outside_the_planned_regions_keep_their_previous_icon_label() {
        // The frame shows a flat crop, which resolves to unknown: outside the planned
        // regions the previous label is kept without looking at the pixels again.
        let world = icon_world(None, Actionability::Confirmed);
        let frame = render(&world);
        let control = FusedControl {
            control: world.controls[3].clone(),
            inner_words: Vec::new(),
            text_kind: None,
            label: None,
        };
        let previous = vec![IconLabel {
            bbox: icon_box(),
            role: Role::IconButton,
            label: "Settings".into(),
        }];
        let config = config(APP, vec![prototype("Settings", APP, &grid(1))]);
        let resolver = config.icons.as_ref();
        let controls = std::slice::from_ref(&control);
        let elsewhere = [bx(0.0, 0.0, 50.0, 50.0)];
        let around = [icon_box()];
        for (scope, kept) in [
            (Scope::Regions(&[]), true),
            (Scope::Regions(&elsewhere), true),
            (Scope::Regions(&around), false),
            (Scope::All, false),
        ] {
            let labels = resolve(controls, &frame, scope, &previous, resolver);
            assert_eq!(labels == previous, kept, "{scope:?}");
            assert!(kept || labels.is_empty(), "{scope:?}");
        }
    }

    #[test]
    fn controls_with_text_or_an_external_label_are_not_icon_candidates() {
        // Prototypes curated from the Save button's and the input's own crops are never
        // consulted: one has its caption, the other takes the "Name" label.
        let world = form();
        let frame = render(&world);
        let crop = |i: usize| grey_grid(&frame, &world.controls[i].bbox).unwrap();
        let mut r = rig_with(
            form(),
            config(
                APP,
                vec![
                    prototype("Field", APP, &crop(0)),
                    prototype("Button", APP, &crop(1)),
                ],
            ),
        );
        let page = r.observe();
        assert!(
            page.elements
                .iter()
                .all(|e| e.label_source != LabelSource::CuratedIcon)
        );
    }
}

// ---- accessibility evidence (ADR-0017) ----

mod accessibility;
mod candidates;
mod clients;
mod concurrency;
mod freshness;
mod identity;
mod occluders;
mod pacing;
mod purge;
mod security;
mod snapshot_age;
mod stop;
mod typing;
mod window_scope;

mod state_bounds;
