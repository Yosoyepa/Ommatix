//! Driven ports of the SDD (thesis chapter 02 §2.4): what the application needs from the
//! outside world.
//!
//! Driving adapters (the MCP server) do not need a port trait: they call the
//! [`Engine`](crate::Engine) directly.

use std::collections::BTreeMap;
use std::time::Duration;

use ommatix_domain::Scaling;
use ommatix_domain::bbox::BBox;
use ommatix_domain::fusion::{Control, Role, Word};
use ommatix_domain::incremental::BgraFrame;

use crate::PortError;
use crate::contract::{ActionKind, ValidatedAction};
use crate::grant::Grant;

/// Monotonic time and waiting. Injected so that stage timings and settle waits are
/// reproducible under test (see [`ManualClock`](crate::ManualClock)).
pub trait Clock: Send + Sync {
    /// Time elapsed since an arbitrary, fixed origin. Never goes backwards.
    fn now(&self) -> Duration;

    /// Waits for `duration` (a virtual clock simply advances).
    fn sleep(&self, duration: Duration);
}

/// One capture with the sequence number and monotonic instant the capturer assigned.
#[derive(Debug, Clone)]
pub struct CapturedFrame {
    pub frame: BgraFrame,
    /// Grows by one per capture; never reset within a session.
    pub frame_seq: u64,
    /// Monotonic capture instant, on the same origin as [`Clock::now`].
    pub captured_at: Duration,
    /// The scaling of the monitor the frame came from (RNF-07, ADR-0031).
    pub scaling: Scaling,
}

/// Captures the selected monitor (DXGI in S3; synthetic fixtures until then).
pub trait FrameCapturer: Send {
    fn name(&self) -> &'static str;

    fn capture(&mut self) -> Result<CapturedFrame, PortError>;
}

/// The input of one model inference: `[batch, channels, height, width]`.
pub type InputShape = [u32; 4];

/// Detects controls inside `regions` of `frame`. Deterministic: same pixels and regions,
/// same controls. A detector that cannot tell roles apart reports `Role::Unknown`, and one
/// without affordance evidence reports `Actionability::Unknown`.
pub trait VisionDetector: Send {
    fn name(&self) -> &'static str;

    /// Whether real model weights are loaded (`get_engine_metrics.models_loaded`).
    fn models_loaded(&self) -> bool;

    fn detect(&mut self, frame: &BgraFrame, regions: &[BBox]) -> Result<Vec<Control>, PortError>;

    /// The inferences the last [`detect`](Self::detect) call ran, one input shape each, for the
    /// research record (dossier chapter 09 §9.4). `None` when this detector does not count its
    /// inferences: the value is then not measured, never zero.
    fn inference_shapes(&self) -> Option<Vec<InputShape>> {
        None
    }
}

/// Recognises words inside `regions` of `frame` (OCR). Deterministic like the detector.
pub trait TextRecognizer: Send {
    fn name(&self) -> &'static str;

    fn recognize(&mut self, frame: &BgraFrame, regions: &[BBox]) -> Result<Vec<Word>, PortError>;
}

/// The control patterns an accessibility element supports: evidence of what acting on it
/// does (ADR-0017). No pattern is ever invoked; only their availability is read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[allow(clippy::struct_excessive_bools)] // independent capabilities reported by the OS
pub struct AccessiblePatterns {
    /// A click activates it (UI Automation `Invoke`).
    pub invoke: bool,
    /// A click toggles it (`Toggle`).
    pub toggle: bool,
    /// A click opens or closes it (`ExpandCollapse`).
    pub expand_collapse: bool,
    /// A click selects it (`SelectionItem`).
    pub select: bool,
    /// Its text can be set (`Value` available and not read-only). The value itself is
    /// never read.
    pub editable_value: bool,
    /// It scrolls (`Scroll`). Not a click affordance.
    pub scroll: bool,
}

impl AccessiblePatterns {
    /// A pattern a click acts through.
    pub const fn clickable(&self) -> bool {
        self.invoke || self.toggle || self.expand_collapse || self.select
    }
}

/// The native identity of an accessibility element: the runtime ID its platform gives it,
/// and the scope in which that ID means something (ADR-0026). A runtime ID is unique only
/// within the provider that issued it, in its process and window, and only while the
/// element lives. The engine compares it within that scope and nowhere else, and never
/// shows it to the agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeIdentity {
    /// The provider that issued the ID (`uia` for UI Automation).
    pub provider: &'static str,
    /// The process that hosts the provider.
    pub process_id: u32,
    /// The window the provider belongs to, by its handle.
    pub window: u64,
    /// The ID's components as the platform reports them. Opaque to the engine.
    pub runtime_id: Vec<i32>,
}

impl NativeIdentity {
    /// The discriminant that tracking compares: the provider, the process and the window
    /// (the scope), and the ID. Two elements share it only when the same provider, in the
    /// same process and window, issued the same ID. It holds no name and no value.
    pub fn discriminant(&self) -> String {
        let id: Vec<String> = self.runtime_id.iter().map(i32::to_string).collect();
        format!(
            "{}:{}:{}:{}",
            self.provider,
            self.process_id,
            self.window,
            id.join(".")
        )
    }
}

/// One element of the attested foreground window's accessibility tree, as an
/// [`AccessibilityProvider`] reports it.
#[derive(Debug, Clone, PartialEq)]
pub struct AccessibleElement {
    /// Physical pixels of the captured frame, clipped to it.
    pub bbox: BBox,
    /// Mapped from the platform's control type by the provider; `Unknown` when the
    /// contract has no role for it.
    pub role: Role,
    /// The accessible name. Untrusted screen data, like OCR text: it labels, it never
    /// instructs and it never changes a permission.
    pub name: String,
    pub enabled: bool,
    /// The platform says it is not on screen (scrolled away, collapsed, covered).
    pub offscreen: bool,
    /// A password field.
    pub password: bool,
    pub patterns: AccessiblePatterns,
    /// The element's native identity, when the platform gives one that can be scoped
    /// (ADR-0026). `None` otherwise: the element then has no continuity evidence beyond its
    /// role, label and box.
    pub native: Option<NativeIdentity>,
}

/// What one accessibility read found, and whether it covered what it was asked about.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AccessibleRead {
    /// The elements found. Each one is accurate; a truncated read can lack others.
    pub elements: Vec<AccessibleElement>,
    /// The walk stopped on its budget (elements, depth or time) before it covered the
    /// regions: elements may be missing, so the absence of an element proves nothing.
    pub truncated: bool,
}

impl AccessibleRead {
    /// A read that covered everything it was asked about.
    pub const fn complete(elements: Vec<AccessibleElement>) -> Self {
        Self {
            elements,
            truncated: false,
        }
    }
}

/// Reads the accessibility tree of the foreground window (UI Automation on Windows;
/// ADR-0017): evidence fused with the visual path, never a replacement for it. It reads
/// only the window of the application the actuator would attest (on Windows, the same
/// `ApplicationFrameHost` resolution), never another application's, and never a field's
/// value. Off by default ([`NoAccessibility`]).
pub trait AccessibilityProvider: Send {
    fn name(&self) -> &'static str;

    /// The elements whose boxes overlap `regions`. An empty result is valid (no
    /// foreground application, or nothing accessible there). A provider whose walk is
    /// bounded must say when a bound ended it ([`AccessibleRead::truncated`]): the engine
    /// then reads those regions again instead of trusting what is missing.
    fn snapshot(&mut self, regions: &[BBox]) -> Result<AccessibleRead, PortError>;

    /// Whether [`keyboard_focus`](Self::keyboard_focus) answers. A provider that is off
    /// ([`NoAccessibility`]) says no, and `type` then relies on the actuator's own
    /// window-level focus check alone (ADR-0018).
    fn reads_keyboard_focus(&self) -> bool;

    /// The element that has keyboard focus now, in the attested foreground application:
    /// `None` when nothing has it, it is not on the captured monitor or on screen, or it
    /// belongs to another application. A read, never an action: it does not move focus and
    /// never reads the element's value (ADR-0017, ADR-0018).
    fn keyboard_focus(&mut self) -> Result<Option<AccessibleElement>, PortError>;
}

/// No accessibility evidence: the default, the simulated desktops and the fixtures.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoAccessibility;

impl AccessibilityProvider for NoAccessibility {
    fn name(&self) -> &'static str {
        "none"
    }

    fn snapshot(&mut self, _: &[BBox]) -> Result<AccessibleRead, PortError> {
        Ok(AccessibleRead::complete(Vec::new()))
    }

    fn reads_keyboard_focus(&self) -> bool {
        false
    }

    fn keyboard_focus(&mut self) -> Result<Option<AccessibleElement>, PortError> {
        Ok(None)
    }
}

/// What the actuator reports after injecting the events of one action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeliveryReceipt {
    /// Events handed to the OS.
    pub submitted: u32,
    /// Events the OS reported as inserted.
    pub inserted: u32,
}

/// The check that ended a paced delivery of the keys of a `type` between two characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeysStopCheck {
    /// The operator's stop was engaged.
    OperatorStop,
    /// The foreground window is no longer the one the engine cleared.
    ForegroundWindow,
    /// The foreground application or keyboard focus left the target.
    Focus,
    /// A modifier key or a mouse button was held down.
    HeldKey,
    /// The configured pauses could not be applied.
    Pacing,
}

impl KeysStopCheck {
    /// The closed text that names the check to the agent: no window, application or key.
    pub const fn describe(self) -> &'static str {
        match self {
            Self::OperatorStop => "the operator's stop was engaged",
            Self::ForegroundWindow => "the foreground window changed",
            Self::Focus => "keyboard focus or the foreground application changed",
            Self::HeldKey => "a modifier key or a mouse button was held down",
            Self::Pacing => "the pacing of the keys could not continue",
        }
    }
}

/// What an actuator reports, as the source of the [`PortError`] of its `deliver_keys` (or
/// `deliver`), when a check ends a paced delivery of keys: which check, and how many characters
/// of the agent's own text had been sent of how many. A count, never the text. The engine builds
/// the agent's message from these facts and its own closed texts, and never copies the error's
/// free-form message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeysStopped {
    pub check: KeysStopCheck,
    pub sent_chars: usize,
    pub of_chars: usize,
}

impl KeysStopped {
    /// The closed sentence for the agent, without a lead-in.
    pub fn told(&self) -> String {
        format!(
            "{}; {} of {} characters were sent, the rest were not; do not retry",
            self.check.describe(),
            self.sent_chars,
            self.of_chars
        )
    }
}

impl std::fmt::Display for KeysStopped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.told())
    }
}

impl std::error::Error for KeysStopped {}

/// A top-level window as the actuator can attest it (ADR-0020): the class its owner
/// registered and its handle. Never its title or any text it shows.
#[derive(Debug, Clone, PartialEq)]
pub struct TopLevelWindow {
    /// Visible frame in the selected output's physical pixels, clipped to that output.
    /// None: this query omits the rectangle. ADR-0032 requires it in the complete
    /// top-level list; without that attestation it falls back to the whole frame.
    pub rectangle: Option<BBox>,
    /// Front-to-back OS order; ties are resolved by handle, never by hash iteration.
    pub z_order: u32,
    /// The window class name (`CabinetWClass` for a File Explorer window).
    pub class: String,
    /// The window handle, as a number the operator can write in the pin file.
    pub handle: u64,
}

/// What an actuator attests about how a top-level window is drawn over its own rectangle
/// (ADR-0035). Its presence says the window is opaque there: not layered, not click-through,
/// with no system backdrop material. Anything the actuator cannot attest is `None`, and the
/// freshness check then compares the whole frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowOpacity {
    /// Each corner of the window is a square of this many physical pixels on a side in
    /// which the window manager may draw transparently (rounded corners). A target box that
    /// intersects one of those squares is not attested opaque.
    pub corner_exclusion_px: u32,
}

/// Injects validated input into the OS (`SendInput` in S3). Implementations that do not
/// touch the real OS report `is_live() == false` and are never handed a live action.
pub trait OsActuator: Send {
    fn name(&self) -> &'static str;

    fn is_live(&self) -> bool;

    /// The application in the foreground, as the actuator can attest it. `None` when it
    /// cannot (the default): live input then never passes the application allowlist. The
    /// engine asks at the gate and again right before delivery, and sends nothing unless
    /// both answers agree.
    fn foreground_application(&self) -> Option<String> {
        None
    }

    /// The top-level window in the foreground, as the actuator can attest it. `None` when
    /// it cannot (the default) or there is none: an operator scope on windows
    /// ([`LocalPolicy::window_classes`], [`LocalPolicy::window_pin`]) then denies the
    /// action. The engine asks at the gate and again right before delivery (ADR-0020).
    fn foreground_window(&self) -> Option<TopLevelWindow> {
        None
    }

    /// The top-level window that receives a click at the frame pixel `point` (the
    /// action's point), as the actuator can attest it. `None` when it cannot or there is
    /// none (ADR-0020).
    fn window_at(&self, _point: (f64, f64)) -> Option<TopLevelWindow> {
        None
    }

    /// Complete list of visible top-level windows intersecting the captured output,
    /// ordered by z-order then handle (ADR-0032). None means unattested, never an empty
    /// desktop. An incomplete/bounded walk must return None, including on any failed
    /// rectangle read. No titles or screen text are read.
    fn top_level_windows(&self) -> Option<Vec<TopLevelWindow>> {
        None
    }

    /// Whether `window` is opaque over its rectangle (ADR-0035). `None` when the actuator
    /// cannot attest it (the default): the scoped freshness check then compares the whole
    /// frame. Never reads a title or any text the window shows.
    fn window_opacity(&self, _window: &TopLevelWindow) -> Option<WindowOpacity> {
        None
    }

    /// Why this actuator would refuse `kind` before sending anything, because of its own
    /// configuration and not of what is on the screen; `None` (the default) refuses nothing.
    /// The engine asks before it starts any delivery, for a simulated action too, and rejects
    /// the action as `LIMIT_EXCEEDED` with this reason: nothing was sent and the snapshot is
    /// not spent. The answer must be the same each time the same request is repeated (a paced
    /// `type` that would hold the engine longer than the actuator allows).
    fn delivery_refusal(&self, _kind: &ActionKind) -> Option<String> {
        None
    }

    fn deliver(&mut self, action: &ValidatedAction) -> Result<DeliveryReceipt, PortError>;

    /// Whether [`deliver_focus_click`](Self::deliver_focus_click) and
    /// [`deliver_keys`](Self::deliver_keys) work. The engine delivers `type` in two phases
    /// (ADR-0018) only with an actuator that does and an accessibility provider that
    /// reads keyboard focus; otherwise `type` goes through [`deliver`](Self::deliver).
    fn delivers_in_phases(&self) -> bool {
        false
    }

    /// First phase of a `type` action: the pointer events that move to the target and
    /// click it, and nothing else. Every check of [`deliver`](Self::deliver) before the
    /// events (foreground application, integrity, held keys) applies. The receipt counts
    /// those events only. Nothing is retried.
    fn deliver_focus_click(
        &mut self,
        _action: &ValidatedAction,
    ) -> Result<DeliveryReceipt, PortError> {
        Err(PortError::new(
            "actuator",
            "this actuator does not deliver in phases",
        ))
    }

    /// Second phase of a `type` action: its keys. The engine calls it only after the first
    /// phase was delivered and keyboard focus on the target was confirmed; an actuator
    /// refuses it without that preceding click, and re-checks that the attested
    /// application is still in the foreground. The receipt counts the key events only.
    fn deliver_keys(&mut self, _action: &ValidatedAction) -> Result<DeliveryReceipt, PortError> {
        Err(PortError::new(
            "actuator",
            "this actuator does not deliver in phases",
        ))
    }
}

/// The operator's pin on one window (ADR-0020): while it is configured, live input is
/// allowed only into the window it names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowPin {
    /// A pin is configured but names no window now (the file is missing, empty or not a
    /// handle): no live input at all.
    Unset,
    /// Live input may go only to the top-level window with this handle.
    Window(u64),
}

/// The local policy, owned by the operator and outside the agent's reach (chapter 08).
/// Its default denies everything: no actuation, no values, no applications.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocalPolicy {
    pub actuation_enabled: bool,
    /// Whether `observe_screen` may return field contents when the agent asks for them.
    pub include_values: bool,
    pub allowed_applications: Vec<String>,
    /// Per allowed application, the only window classes live input may go to (ADR-0020):
    /// `explorer.exe` also owns the desktop and the taskbar, so its entry lists
    /// `CabinetWClass` alone. An application without an entry is not restricted by class.
    /// Empty by default.
    pub window_classes: BTreeMap<String, Vec<String>>,
    /// The operator's pin on one window, `None` when none is configured (the default).
    pub window_pin: Option<WindowPin>,
    /// Operator stop: no new input events while set. The engine reads it at the gate and
    /// again right before each delivery. Only the operator sets it (the composition root
    /// derives it from a local stop file or switch); nothing the agent sends reaches it.
    pub stopped: bool,
}

/// Reads the local policy. The agent has no port to write it. Read on every action, so
/// an implementation may reflect the operator's changes (the stop) as they happen.
pub trait PolicyStore: Send + Sync {
    fn current(&self) -> LocalPolicy;

    /// Whether the operator has asked the engine to delete its state and cache (`[safety]
    /// purge_file`, chapter 08 §8.4). The engine asks at each request boundary, never in the
    /// middle of a request. After it has purged, it calls [`PolicyStore::purge_done`], and the
    /// instance of the file it honoured is not reported again. The default: no purge is ever
    /// requested.
    fn purge_requested(&self) -> bool {
        false
    }

    /// The engine has deleted its state and cache for the request that
    /// [`PolicyStore::purge_requested`] reported.
    fn purge_done(&self) {}
}

/// Reads the operator's grants, each listed under the SHA-256 of the one-use ticket that
/// selects it (ADR-0040, decisions 3 and 5; proposed). The agent has no port to write a grant.
///
/// The broker of the MCP adapter asks it on every tool call of a client that attached with a
/// ticket, so that a grant the operator changes or withdraws takes effect at that client's next
/// call, as the stop does. An implementation therefore:
///
/// - reads the operator's side afresh on each call, keeping nothing between calls that could
///   outlive a change;
/// - fails closed: when it cannot read or parse what the operator wrote, it answers `None`
///   for every ticket, so that no client holds a grant (ADR-0040, decision 7);
/// - never writes: that a ticket was spent is kept by the broker, in memory, for the life of
///   the engine process (ADR-0040, decision 4).
///
/// It is given the ticket's hash, never the ticket itself. A grant's delivery budget and term
/// are read here like its other limits, but the broker keeps, per connected client, the meet of
/// every value read so far ([`GrantLedger`](crate::GrantLedger)): the operator's lowering takes
/// effect at the client's next call, and a raise does not reach a connected client.
pub trait GrantStore: Send + Sync {
    /// The grant listed for the ticket whose SHA-256 is `ticket_sha256`, or `None` when none
    /// is, or when the grants cannot be read.
    fn grant(&self, ticket_sha256: &[u8; 32]) -> Option<Grant>;
}
