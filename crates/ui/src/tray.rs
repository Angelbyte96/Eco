//! The top-bar indicator (S2/S3): a StatusNotifierItem drawn with Eco's glyph.
//!
//! Everything that can be decided without D-Bus is a pure function so it is
//! unit-tested: the state → icon mapping, the animation frames, the menu model
//! and the ARGB32 conversion. The ksni callbacks only send on channels: doing
//! anything blocking there would freeze the menu GNOME Shell is drawing.
//!
//! The StatusNotifierItem (ksni) only exists on Linux. Windows has its own
//! notification-area icon in [`windows`] (S7) that reuses the same pure logic;
//! on any other system [`start`] answers `None` and the window stays visible
//! instead.

#[cfg(not(windows))]
use std::sync::{Arc, Mutex};
#[cfg(target_os = "linux")]
use std::thread;
#[cfg(not(windows))]
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use eco_core::{DictationState, DriverCommand};
use flume::Sender;
#[cfg(target_os = "linux")]
use flume::{Receiver, RecvTimeoutError};
#[cfg(target_os = "linux")]
use ksni::blocking::TrayMethods;
use resvg::{tiny_skia, usvg};
#[cfg(target_os = "linux")]
use tracing::info;
#[cfg(not(windows))]
use tracing::warn;

use crate::presenter::UiSection;

/// The notification-area icon on Windows (S7).
#[cfg(windows)]
pub mod windows;

/// How long each animation frame stays on screen while transcribing (S2).
pub const FRAME_INTERVAL: Duration = Duration::from_millis(150);

/// How long the green check stays before the icon goes back to rest (S2).
pub const READY_HOLD: Duration = Duration::from_secs(3);

/// Shortest time the moving icon stays before the green check, so a fast
/// GPU transcription is still seen (S9). The text itself is not delayed.
pub const WORKING_HOLD: Duration = Duration::from_millis(1200);

/// Quiet time the bar needs before a different icon is pushed (S10).
///
/// ubuntu-appindicators only re-reads `IconPixmap` when a `NewIcon` arrives, and
/// a signal that lands while it is still reading is only remembered in a set the
/// running pass already cleared (`if (this._signalsAccumulator) return;` and
/// `_accumulatedProperties.clear()`, appIndicator.js:253-269), so the last signal
/// of a burst is lost. A still icon pushed right behind the transcription frames
/// never reached the bar, which is why the check was missing after long
/// dictations (L14). Waiting for a quiet moment turns that push into a read the
/// bar can finish.
pub const QUIET_GAP: Duration = Duration::from_millis(350);

/// Sizes offered to the host; GNOME picks the one that fits the panel.
pub const ICON_SIZES: [i32; 5] = [16, 22, 24, 32, 48];

/// Rest colour: a gray glyph (S2).
pub const IDLE_COLOR: &str = "#c9ccd1";
/// Recording colour: red with a dot (S2).
pub const RECORDING_COLOR: &str = "#ff3b4e";
/// Brand colour while the model or the transcription works (S2).
pub const BRAND_COLOR: &str = "#3ee8ff";
/// The check that celebrates a finished transcription (S2).
pub const READY_COLOR: &str = "#3fb950";
/// Errors use the same red as recording, without the dot (S2).
pub const ERROR_COLOR: &str = "#ff3b4e";

/// The glyph, copied from `design/eco-logo/svg/03-onda-en-capsula-barra.svg`.
const TRAY_SVG: &str = include_str!("../../../assets/eco-tray.svg");

/// Sound waves shown in each animation frame while transcribing, as
/// `(inner, outer)` (S9, L15 «A · Ondas»): they radiate from the microphone.
const WAVE_FRAMES: [(bool, bool); 4] = [(false, false), (true, false), (true, true), (false, true)];

/// First menu line while nothing is recording (S3).
pub const START_LABEL: &str = "Grabar";
/// First menu line while a recording is running (S3).
pub const STOP_LABEL: &str = "Detener";

/// Hides one layer of the glyph, or leaves it visible when empty.
const SHOWN: &str = "";
const HIDDEN: &str = " display=\"none\"";

/// What the top bar shows for a dictation state (S2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconKind {
    Idle,
    Recording,
    Working,
    Ready,
    Error,
}

impl IconKind {
    /// Tint applied to `currentColor` in the glyph.
    pub fn color(self) -> &'static str {
        match self {
            IconKind::Idle => IDLE_COLOR,
            IconKind::Recording | IconKind::Error => RECORDING_COLOR,
            IconKind::Working => BRAND_COLOR,
            IconKind::Ready => READY_COLOR,
        }
    }
}

/// Commands the tray sends to the GPUI main thread (T4).
///
/// The callbacks must never block, so the window is opened, focused or quit
/// from the main thread that receives these.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiCommand {
    OpenTranscript,
    OpenHistory,
    OpenSettings,
    /// Double click on the icon: open the window on the selected section (S3).
    OpenWindow,
    Copy,
    Quit,
}

impl UiCommand {
    /// The window section this command asks for, if it asks for one (S4).
    pub fn section(self) -> Option<UiSection> {
        match self {
            UiCommand::OpenTranscript => Some(UiSection::Transcript),
            UiCommand::OpenHistory => Some(UiSection::History),
            UiCommand::OpenSettings => Some(UiSection::Settings),
            // Copy and quit work with or without a window; a double click
            // keeps whatever section is already selected.
            UiCommand::OpenWindow | UiCommand::Copy | UiCommand::Quit => None,
        }
    }

    /// Whether this command shows the window (opening or focusing it).
    pub fn presents_window(self) -> bool {
        self == UiCommand::OpenWindow || self.section().is_some()
    }
}

/// One line of the tray menu (S3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuEntry {
    Item {
        label: &'static str,
        enabled: bool,
        action: MenuAction,
    },
    Separator,
}

/// What a menu line does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuAction {
    Toggle,
    OpenTranscript,
    Copy,
    OpenHistory,
    OpenSettings,
    Quit,
}

/// The icon a dictation state maps to, before the "ready" check expires (S2).
pub fn icon_kind(state: &DictationState) -> IconKind {
    match state {
        DictationState::Idle => IconKind::Idle,
        DictationState::Recording | DictationState::Reconnecting => IconKind::Recording,
        DictationState::WaitingForModel | DictationState::Transcribing { .. } => IconKind::Working,
        DictationState::Ready { .. } => IconKind::Ready,
        DictationState::Error { .. } => IconKind::Error,
    }
}

/// The icon actually drawn: the green check lasts [`READY_HOLD`] and then rest.
///
/// The dictation state itself does not change: the text stays available in the
/// menu while the icon goes back to the gray glyph (S2).
pub fn shown_kind(kind: IconKind, since: Duration) -> IconKind {
    match kind {
        IconKind::Ready if since >= READY_HOLD => IconKind::Idle,
        other => other,
    }
}

/// Whether the moving icon has to stay a little longer before `next` (S9):
/// only the green check waits, until `Working` was shown for [`WORKING_HOLD`].
pub fn holds_working(current: IconKind, next: IconKind, working_for: Duration) -> bool {
    current == IconKind::Working && next == IconKind::Ready && working_for < WORKING_HOLD
}

/// How many frames a kind animates; everything but `Working` is still.
pub fn frame_count(kind: IconKind) -> usize {
    if kind == IconKind::Working { 4 } else { 1 }
}

/// How long the indicator thread may sleep before the icon has to change.
///
/// `None` means the icon is still and stays so until the next state update, so
/// the thread blocks instead of waking every frame.
pub fn next_wait(kind: IconKind, since: Duration) -> Option<Duration> {
    match shown_kind(kind, since) {
        IconKind::Working => Some(FRAME_INTERVAL),
        IconKind::Ready => Some(READY_HOLD.saturating_sub(since)),
        _ => None,
    }
}

/// Whether a new state restarts the animation and the check timer: only a
/// different icon does, so progress updates while transcribing keep cycling.
pub fn restarts_clock(current: IconKind, next: IconKind) -> bool {
    current != next
}

/// The frame shown after `elapsed`, advancing every [`FRAME_INTERVAL`].
pub fn frame_at(kind: IconKind, elapsed: Duration) -> usize {
    let frames = frame_count(kind);
    let step = FRAME_INTERVAL.as_millis().max(1);
    ((elapsed.as_millis() / step) as usize) % frames
}

/// The indicator's timing without D-Bus: what to draw now and when to wake up.
///
/// The clock is injected (`Instant`) instead of read from the wall, so a whole
/// dictation, progress updates included, is replayed in the tests (S10).
#[derive(Debug)]
pub struct IconClock {
    /// Kind the driver asked for, before the working hold and the check (S9).
    requested: IconKind,
    /// When `requested` starts being shown. It lies in the future while a kind
    /// change waits for the bar to be quiet (S10), and it is rebased to the push
    /// the bar really took, so the holds run from the icon reaching the bar and
    /// not from the moment it was asked for (R3-001).
    requested_at: Instant,
    /// Kind the bar took last, so what it draws now.
    drawn: IconKind,
    /// A check waiting for the moving icon to be seen long enough (S9).
    pending: Option<IconKind>,
    /// Last `(kind, frame)` the bar took.
    acknowledged: Option<(IconKind, usize)>,
    /// Frame pushed whose `Handle::update` result is not known yet (R4-001).
    unconfirmed: Option<(Instant, IconKind, usize)>,
    /// When the last frame was pushed; the quiet gap runs from here (S10).
    pushed_at: Option<Instant>,
    /// A repeated still state asked for its icon to be pushed once more (R4-001).
    repair: bool,
}

impl IconClock {
    /// Starts at rest: the item is registered with the rest glyph already.
    pub fn new(now: Instant) -> Self {
        Self {
            requested: IconKind::Idle,
            requested_at: now,
            drawn: IconKind::Idle,
            pending: None,
            acknowledged: Some((IconKind::Idle, 0)),
            unconfirmed: None,
            pushed_at: None,
            repair: false,
        }
    }

    /// Applies one dictation state. Only a different icon restarts the animation
    /// and the check, so progress updates keep the frames cycling.
    pub fn on_state(&mut self, next: IconKind, now: Instant) {
        let elapsed = self.shown_for(now);
        if holds_working(self.requested, next, elapsed) {
            // S9: the check waits; the menu gets the text right away.
            self.pending = Some(next);
            return;
        }
        self.pending = None;
        if restarts_clock(self.requested, next) {
            self.requested = next;
            self.requested_at = self.quiet_start(now);
        } else if self.pushed_at.is_some()
            && matches!(next, IconKind::Ready | IconKind::Error)
            && shown_kind(self.requested, elapsed) == next
        {
            // R4-001: the check and the error are pushed only once, and the bar
            // may have dropped them, so the driver repeating that state asks for
            // another push (bounded by the quiet gap in `push` and `wait`). The
            // rest and recording glyphs stay for long and are never re-pushed
            // (L23), so a repeated state cannot keep the thread awake.
            self.repair = true;
        }
    }

    /// The icon the bar should show now, once a deferred check is released.
    pub fn tick(&mut self, now: Instant) -> (IconKind, usize) {
        if let Some(next) = self.pending
            && !holds_working(self.requested, next, self.shown_for(now))
        {
            self.pending = None;
            self.requested = next;
            self.requested_at = self.quiet_start(now);
        }
        let elapsed = self.shown_for(now);
        let shown = shown_kind(self.requested, elapsed);
        (shown, frame_at(shown, elapsed))
    }

    /// The update to push now, if any: a new frame, and for a different icon also
    /// a bar that had [`QUIET_GAP`] to read the previous one (S10).
    ///
    /// The frame only counts as drawn once [`Self::confirm`] answers: a push the
    /// bar never took is offered again after the quiet gap (R4-001).
    pub fn push(&mut self, now: Instant) -> Option<(IconKind, usize)> {
        let next = self.tick(now);
        if now < self.requested_at {
            // A kind change still waits for the quiet bar, and it supersedes any
            // frame the bar did not take before.
            self.unconfirmed = None;
            return None;
        }
        let retry = self.retry_due(now);
        if self.acknowledged == Some(next) && !retry && !self.repair_due(now) {
            return None;
        }
        if self.unconfirmed_matches(next) && !retry {
            return None;
        }
        self.unconfirmed = Some((now, next.0, next.1));
        self.pushed_at = Some(now);
        Some(next)
    }

    /// Records whether the bar took the frame [`Self::push`] returned (R4-001).
    ///
    /// ksni's `Handle::update` answers `None` only when the item is gone, but an
    /// update is not drawn before it returns either, so only an accepted frame
    /// counts as drawn and a failed push stays retryable instead of lost.
    pub fn confirm(&mut self, accepted: bool) {
        if !accepted {
            // Not taken: the attempt stays outstanding, so `push` offers it again
            // only after the quiet gap and `wait` schedules that retry (R4-001).
            return;
        }
        let Some((at, kind, frame)) = self.unconfirmed.take() else {
            return;
        };
        // R4-002: a repaired still icon is what the bar shows from now on, so
        // its hold restarts too, like a kind that reaches the bar for the first time.
        let repaired = self.repair && self.drawn == kind;
        if self.drawn != kind || repaired {
            self.drawn = kind;
            if kind == self.requested {
                // R3-001: the kind reaches the bar now, so its hold (and its
                // animation) starts here and not at the requested moment, which
                // a late wake leaves far in the past.
                self.requested_at = at;
            }
        }
        self.acknowledged = Some((kind, frame));
        self.repair = false;
    }

    /// How long the driver may sleep; `None` blocks until the next update.
    pub fn wait(&self, now: Instant) -> Option<Duration> {
        let elapsed = self.shown_for(now);
        let mut wait = next_wait(self.requested, elapsed);
        if now < self.requested_at {
            // A kind change held back by the quiet gap has its own deadline.
            wait = sooner(wait, self.requested_at.saturating_duration_since(now));
        }
        if self.pending.is_some() {
            wait = sooner(wait, WORKING_HOLD.saturating_sub(elapsed));
        }
        if self.unconfirmed.is_some() || self.repair {
            // A frame the bar did not take, or the repeat the driver asked for,
            // goes out once the bar is quiet again (R4-001): retries are bounded
            // by the quiet gap and also wait for a held-back kind change.
            let at = self.requested_at.max(self.quiet_deadline().unwrap_or(now));
            wait = sooner(wait, at.saturating_duration_since(now));
        }
        wait
    }

    /// How long the requested kind has been on the bar.
    ///
    /// Zero until a push draws it: `requested_at` is either the earliest moment
    /// that may happen or the moment it did (`confirm`), never the request.
    fn shown_for(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.requested_at)
    }

    /// Whether the bar still owes an answer for the last push and had the quiet
    /// gap to give it (R4-001).
    fn retry_due(&self, now: Instant) -> bool {
        self.unconfirmed.is_some() && self.quiet_deadline().is_some_and(|at| now >= at)
    }

    /// Whether the repeat the driver asked for may go out now: only once the bar
    /// had [`QUIET_GAP`] since the last push, so it never becomes a busy loop
    /// (R4-001).
    fn repair_due(&self, now: Instant) -> bool {
        self.repair && self.quiet_deadline().is_some_and(|at| now >= at)
    }

    /// Whether the unanswered push is exactly this frame.
    fn unconfirmed_matches(&self, next: (IconKind, usize)) -> bool {
        self.unconfirmed
            .is_some_and(|(_, kind, frame)| (kind, frame) == next)
    }

    /// The moment the bar had [`QUIET_GAP`] after the last push (S10).
    fn quiet_deadline(&self) -> Option<Instant> {
        self.pushed_at.map(|at| at + QUIET_GAP)
    }

    /// When a kind change may start being shown: never right behind a push, so
    /// the bar is idle when the `NewIcon` for it arrives (S10).
    fn quiet_start(&self, now: Instant) -> Instant {
        match self.pushed_at {
            Some(at) => (at + QUIET_GAP).max(now),
            None => now,
        }
    }
}

/// The earlier of two optional waits.
fn sooner(wait: Option<Duration>, after: Duration) -> Option<Duration> {
    Some(wait.map_or(after, |current| current.min(after)))
}

/// Whether this push is the first of a new icon kind, so the log gets one line
/// per shown icon and not one per animation frame (S10).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn first_of_kind(logged: Option<IconKind>, kind: IconKind) -> bool {
    logged != Some(kind)
}

/// The glyph for one frame, with `currentColor` re-tinted and the layers chosen.
pub fn icon_svg(kind: IconKind, frame: usize) -> String {
    let frame = frame % frame_count(kind);
    // S9/L15: while transcribing the whole microphone sends sound waves to both
    // sides; no other state draws them.
    let (inner, outer) = if kind == IconKind::Working {
        WAVE_FRAMES[frame]
    } else {
        (false, false)
    };
    let layer = |shown: bool| if shown { SHOWN } else { HIDDEN };
    // R2-002: the layer is the microphone itself (capsule, stand, collar), so it
    // is not named after the wave of the logo it came from.
    let (mic, check, dot) = match kind {
        IconKind::Recording => (SHOWN, HIDDEN, SHOWN),
        IconKind::Working => (SHOWN, HIDDEN, HIDDEN),
        IconKind::Ready => (HIDDEN, SHOWN, HIDDEN),
        IconKind::Idle | IconKind::Error => (SHOWN, HIDDEN, HIDDEN),
    };
    TRAY_SVG
        .replace("currentColor", kind.color())
        .replace("{{MIC}}", mic)
        .replace("{{WAVE_IN}}", layer(inner))
        .replace("{{WAVE_OUT}}", layer(outer))
        .replace("{{CHECK}}", check)
        .replace("{{DOT}}", dot)
}

/// Recovers one colour channel from its premultiplied value.
fn unpremultiply(channel: u8, alpha: u8) -> u8 {
    if alpha == 0 {
        0
    } else {
        let scaled = u16::from(channel) * 255 + u16::from(alpha) / 2;
        (scaled / u16::from(alpha)).min(255) as u8
    }
}

/// Converts the premultiplied RGBA output of tiny-skia to ARGB32 network order.
///
/// The StatusNotifierItem spec orders the bytes as alpha, red, green, blue and
/// the host does not un-premultiply, so the colour is recovered first.
pub fn to_argb32(premultiplied_rgba: &[u8]) -> Vec<u8> {
    let mut argb = Vec::with_capacity(premultiplied_rgba.len());
    let (pixels, _) = premultiplied_rgba.as_chunks::<4>();
    for pixel in pixels {
        let alpha = pixel[3];
        argb.extend_from_slice(&[
            alpha,
            unpremultiply(pixel[0], alpha),
            unpremultiply(pixel[1], alpha),
            unpremultiply(pixel[2], alpha),
        ]);
    }
    argb
}

/// Converts the premultiplied RGBA output of tiny-skia to straight RGBA.
///
/// Windows icons (`tray_icon::Icon::from_rgba`) take the colour already
/// un-premultiplied, in red, green, blue, alpha order.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn to_straight_rgba(premultiplied_rgba: &[u8]) -> Vec<u8> {
    let mut rgba = Vec::with_capacity(premultiplied_rgba.len());
    let (pixels, _) = premultiplied_rgba.as_chunks::<4>();
    for pixel in pixels {
        let alpha = pixel[3];
        rgba.extend_from_slice(&[
            unpremultiply(pixel[0], alpha),
            unpremultiply(pixel[1], alpha),
            unpremultiply(pixel[2], alpha),
            alpha,
        ]);
    }
    rgba
}

/// Draws an SVG into a `size` × `size` premultiplied pixmap; `None` if it
/// cannot be parsed.
fn render_pixmap(svg: &str, size: i32) -> Option<tiny_skia::Pixmap> {
    let tree = usvg::Tree::from_str(svg, &usvg::Options::default()).ok()?;
    let side = size.max(1) as u32;
    let source = tree.size();
    if source.width() <= 0.0 || source.height() <= 0.0 {
        return None;
    }
    let mut pixmap = tiny_skia::Pixmap::new(side, side)?;
    let transform = tiny_skia::Transform::from_scale(
        side as f32 / source.width(),
        side as f32 / source.height(),
    );
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    Some(pixmap)
}

/// Renders an SVG to `size` × `size` ARGB32 pixels; `None` if it cannot be parsed.
pub fn render_argb32(svg: &str, size: i32) -> Option<Vec<u8>> {
    Some(to_argb32(render_pixmap(svg, size)?.data()))
}

/// Renders an SVG to `size` × `size` straight RGBA pixels; `None` if it cannot
/// be parsed.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn render_rgba(svg: &str, size: i32) -> Option<Vec<u8>> {
    Some(to_straight_rgba(render_pixmap(svg, size)?.data()))
}

/// The pixmaps for one frame of `kind`, one per size in [`ICON_SIZES`].
#[cfg(target_os = "linux")]
pub fn icon_pixmaps(kind: IconKind, frame: usize) -> Vec<ksni::Icon> {
    let svg = icon_svg(kind, frame);
    ICON_SIZES
        .iter()
        .filter_map(|&size| match render_argb32(&svg, size) {
            Some(data) => Some(ksni::Icon {
                width: size,
                height: size,
                data,
            }),
            None => {
                warn!(?kind, size, "no se pudo dibujar el icono de la bandeja");
                None
            }
        })
        .collect()
}

/// The menu model for a dictation state (S3): never empty, first line toggles.
pub fn menu_entries(state: &DictationState) -> Vec<MenuEntry> {
    let recording = matches!(
        state,
        DictationState::Recording | DictationState::Reconnecting
    );
    // While the model loads or transcribes a new recording cannot start yet.
    let busy = matches!(
        state,
        DictationState::WaitingForModel | DictationState::Transcribing { .. }
    );
    let has_text = matches!(state, DictationState::Ready { text } if !text.trim().is_empty());
    vec![
        MenuEntry::Item {
            label: if recording { STOP_LABEL } else { START_LABEL },
            enabled: !busy,
            action: MenuAction::Toggle,
        },
        MenuEntry::Item {
            label: "Ver transcripción",
            enabled: has_text,
            action: MenuAction::OpenTranscript,
        },
        MenuEntry::Item {
            label: "Copiar",
            enabled: has_text,
            action: MenuAction::Copy,
        },
        MenuEntry::Item {
            label: "Historial",
            enabled: true,
            action: MenuAction::OpenHistory,
        },
        MenuEntry::Item {
            label: "Ajustes",
            enabled: true,
            action: MenuAction::OpenSettings,
        },
        MenuEntry::Separator,
        MenuEntry::Item {
            label: "Salir",
            enabled: true,
            action: MenuAction::Quit,
        },
    ]
}

/// Stable id of a menu line, so a menu event maps back to its action.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn menu_id(action: MenuAction) -> &'static str {
    match action {
        MenuAction::Toggle => "eco.toggle",
        MenuAction::OpenTranscript => "eco.transcript",
        MenuAction::Copy => "eco.copy",
        MenuAction::OpenHistory => "eco.history",
        MenuAction::OpenSettings => "eco.settings",
        MenuAction::Quit => "eco.quit",
    }
}

/// The action behind a menu id; `None` for an id Eco never gave.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn menu_action(id: &str) -> Option<MenuAction> {
    [
        MenuAction::Toggle,
        MenuAction::OpenTranscript,
        MenuAction::Copy,
        MenuAction::OpenHistory,
        MenuAction::OpenSettings,
        MenuAction::Quit,
    ]
    .into_iter()
    .find(|&action| menu_id(action) == id)
}

/// What a menu line asks of the window; `None` for the toggle, which goes to the
/// driver instead.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn menu_ui_command(action: MenuAction) -> Option<UiCommand> {
    match action {
        MenuAction::Toggle => None,
        MenuAction::OpenTranscript => Some(UiCommand::OpenTranscript),
        MenuAction::Copy => Some(UiCommand::Copy),
        MenuAction::OpenHistory => Some(UiCommand::OpenHistory),
        MenuAction::OpenSettings => Some(UiCommand::OpenSettings),
        MenuAction::Quit => Some(UiCommand::Quit),
    }
}

/// Starts the indicator on its own thread (S2/S3).
///
/// Returns `None` when the desktop has no StatusNotifierItem watcher (for
/// example the ubuntu-appindicators extension is disabled); the caller then
/// keeps the window visible instead of leaving an invisible application.
#[cfg(target_os = "linux")]
pub fn start(commands: Sender<DriverCommand>, ui: Sender<UiCommand>) -> Option<TrayHandle> {
    let tray = EcoTray {
        state: DictationState::Idle,
        kind: IconKind::Idle,
        frame: 0,
        images: Images::new(IconKind::Idle),
        commands,
        ui,
    };
    // Registering the item talks to the session bus, so a failure is a warning
    // and not a startup error: the shortcut has to keep working either way.
    let handle = match tray.spawn() {
        Ok(handle) => handle,
        Err(err) => {
            warn!(
                error = %err,
                "no se pudo crear el icono de la barra superior (¿está habilitada la extensión ubuntu-appindicators?)"
            );
            return None;
        }
    };
    let (updates, update_rx) = flume::unbounded();
    let thread = thread::Builder::new()
        .name("eco-tray".into())
        .spawn(move || run_indicator(handle, update_rx))
        .map_err(|err| warn!(error = %err, "no se pudo iniciar el hilo de la bandeja"))
        .ok()?;
    Some(TrayHandle {
        updates,
        thread: Arc::new(Mutex::new(Some(thread))),
    })
}

/// The notification-area icon (S7); must run on the thread that pumps the
/// window messages, which for Eco is the main thread GPUI runs on.
#[cfg(windows)]
pub fn start(commands: Sender<DriverCommand>, ui: Sender<UiCommand>) -> Option<TrayHandle> {
    windows::start(commands, ui)
}

/// No indicator on this platform yet: the window stays visible.
#[cfg(not(any(target_os = "linux", windows)))]
pub fn start(_commands: Sender<DriverCommand>, _ui: Sender<UiCommand>) -> Option<TrayHandle> {
    warn!("este sistema todavía no tiene icono en la bandeja; la ventana queda visible");
    None
}

/// Renders one frame for each size, once per icon kind.
#[cfg(target_os = "linux")]
struct Images {
    kind: IconKind,
    frames: Vec<Vec<ksni::Icon>>,
}

#[cfg(target_os = "linux")]
impl Images {
    fn new(kind: IconKind) -> Self {
        let frames = (0..frame_count(kind))
            .map(|frame| icon_pixmaps(kind, frame))
            .collect();
        Self { kind, frames }
    }

    fn frame(&self, index: usize) -> Vec<ksni::Icon> {
        let index = if self.frames.len() > 1 {
            index % self.frames.len()
        } else {
            0
        };
        self.frames.get(index).cloned().unwrap_or_default()
    }
}

/// The StatusNotifierItem itself.
///
/// The callbacks only send on channels: anything blocking would freeze the
/// menu GNOME Shell is drawing (L6).
#[cfg(target_os = "linux")]
struct EcoTray {
    /// Real dictation state, used by the menu (the text stays reachable even
    /// after the green check expires).
    state: DictationState,
    kind: IconKind,
    frame: usize,
    images: Images,
    commands: Sender<DriverCommand>,
    ui: Sender<UiCommand>,
}

#[cfg(target_os = "linux")]
impl EcoTray {
    fn set_state(&mut self, state: DictationState) {
        self.state = state;
    }

    fn set_icon(&mut self, kind: IconKind, frame: usize) {
        if self.images.kind != kind {
            self.images = Images::new(kind);
        }
        self.kind = kind;
        self.frame = frame;
    }

    /// The callback for one menu line; it only sends on the matching channel.
    fn menu_callback(&self, action: MenuAction) -> Box<dyn Fn(&mut Self) + Send> {
        match action {
            MenuAction::Toggle => {
                let commands = self.commands.clone();
                Box::new(move |_tray: &mut Self| {
                    let _ = commands.send(DriverCommand::Toggle);
                })
            }
            other => {
                let ui = self.ui.clone();
                let command = match other {
                    MenuAction::OpenTranscript => UiCommand::OpenTranscript,
                    MenuAction::Copy => UiCommand::Copy,
                    MenuAction::OpenHistory => UiCommand::OpenHistory,
                    MenuAction::OpenSettings => UiCommand::OpenSettings,
                    MenuAction::Quit => UiCommand::Quit,
                    MenuAction::Toggle => UiCommand::Copy,
                };
                Box::new(move |_tray: &mut Self| {
                    let _ = ui.send(command);
                })
            }
        }
    }
}

#[cfg(target_os = "linux")]
impl ksni::Tray for EcoTray {
    fn id(&self) -> String {
        "eco".into()
    }

    fn title(&self) -> String {
        "Eco — dictado local".into()
    }

    /// Pixmaps only: a icon name would win over them in ubuntu-appindicators
    /// (L6), and the themed icons cannot follow the dictation state.
    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        self.images.frame(self.frame)
    }

    /// Double click: open the window (S3, L10); recording stays in the menu
    /// and the shortcut.
    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.ui.send(UiCommand::OpenWindow);
    }

    /// Middle click: does nothing (S3, L10), so it never records by accident.
    fn secondary_activate(&mut self, _x: i32, _y: i32) {}

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        menu_entries(&self.state)
            .into_iter()
            .map(|entry| match entry {
                MenuEntry::Separator => ksni::MenuItem::Separator,
                MenuEntry::Item {
                    label,
                    enabled,
                    action,
                } => ksni::menu::StandardItem {
                    label: label.into(),
                    enabled,
                    activate: self.menu_callback(action),
                    ..Default::default()
                }
                .into(),
            })
            .collect()
    }
}

/// Drives the indicator: applies state changes and swaps animation frames.
///
/// All the timing lives in [`IconClock`]; this thread only forwards its decisions
/// to ksni.
#[cfg(target_os = "linux")]
fn run_indicator(handle: ksni::blocking::Handle<EcoTray>, updates: Receiver<TrayUpdate>) {
    let mut clock = IconClock::new(Instant::now());
    // Only for the log line: one entry per shown icon, not per animation frame.
    let mut logged: Option<IconKind> = None;
    loop {
        let received = match clock.wait(Instant::now()) {
            Some(wait) => updates.recv_timeout(wait),
            None => updates.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        match received {
            Ok(TrayUpdate::State(next)) => {
                let now = Instant::now();
                clock.on_state(icon_kind(&next), now);
                // One update per change: the menu and the icon travel together,
                // and the icon only when the clock says the bar is ready for it
                // (S10). The menu never waits, so the text stays reachable (S9).
                match clock.push(now) {
                    Some((kind, frame)) => {
                        let taken = handle
                            .update(move |tray| {
                                tray.set_state(next);
                                tray.set_icon(kind, frame);
                            })
                            .is_some();
                        // R4-001: the frame only counts as drawn once the item
                        // took it, so a failed push is retried instead of lost.
                        clock.confirm(taken);
                        if !taken {
                            warn!("el icono de la barra ya no acepta actualizaciones");
                            break;
                        }
                        logged = log_icon(logged, kind);
                    }
                    None => {
                        // The menu still follows the state even when the icon
                        // has to wait for the bar (S9).
                        if handle.update(move |tray| tray.set_state(next)).is_none() {
                            warn!("el icono de la barra ya no acepta actualizaciones");
                            break;
                        }
                    }
                }
            }
            Ok(TrayUpdate::Stop) => break,
            Err(RecvTimeoutError::Timeout) => {
                let now = Instant::now();
                if let Some((kind, frame)) = clock.push(now) {
                    let taken = handle
                        .update(move |tray| tray.set_icon(kind, frame))
                        .is_some();
                    clock.confirm(taken);
                    if !taken {
                        warn!("el icono de la barra ya no acepta actualizaciones");
                        break;
                    }
                    logged = log_icon(logged, kind);
                }
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    handle.shutdown().wait();
}

/// Writes one line per shown icon kind, so a missing check is diagnosable from
/// `serve.log` (S10).
#[cfg(target_os = "linux")]
fn log_icon(logged: Option<IconKind>, kind: IconKind) -> Option<IconKind> {
    if first_of_kind(logged, kind) {
        info!(kind = ?kind, "icono de la barra");
    }
    Some(kind)
}

/// Handle used to update and stop the indicator.
#[derive(Clone)]
pub struct TrayHandle {
    updates: Sender<TrayUpdate>,
    #[cfg(not(windows))]
    thread: Arc<Mutex<Option<JoinHandle<()>>>>,
}

impl TrayHandle {
    /// Shows the icon for `state` (S2).
    pub fn show(&self, state: &DictationState) {
        let _ = self.updates.send(TrayUpdate::State(state.clone()));
    }

    /// Stops the indicator and waits for its thread («Salir», S5).
    pub fn shutdown(&self) {
        let _ = self.updates.send(TrayUpdate::Stop);
        #[cfg(not(windows))]
        {
            let thread = self.thread.lock().ok().and_then(|mut slot| slot.take());
            if let Some(thread) = thread {
                let _ = thread.join();
            }
        }
        // The icon lives on the main thread: dropping it there removes it from
        // the notification area right away, even if the GPUI loop already ended.
        #[cfg(windows)]
        windows::remove_icon();
    }
}

/// What the tray thread receives.
#[cfg_attr(not(any(target_os = "linux", windows)), allow(dead_code))]
enum TrayUpdate {
    State(DictationState),
    Stop,
}

#[cfg(test)]
mod tests {
    #[test]
    fn idle_icons_sleep_until_the_next_update() {
        use super::*;
        assert_eq!(next_wait(IconKind::Idle, Duration::ZERO), None);
        assert_eq!(next_wait(IconKind::Recording, Duration::from_secs(9)), None);
        assert_eq!(next_wait(IconKind::Error, Duration::ZERO), None);
        assert_eq!(
            next_wait(IconKind::Working, Duration::from_secs(2)),
            Some(FRAME_INTERVAL)
        );
        assert_eq!(
            next_wait(IconKind::Ready, Duration::from_secs(1)),
            Some(Duration::from_secs(2))
        );
        assert_eq!(next_wait(IconKind::Ready, READY_HOLD), None);
    }

    #[test]
    fn progress_updates_do_not_restart_the_animation() {
        use super::*;
        assert!(!restarts_clock(IconKind::Working, IconKind::Working));
        assert!(restarts_clock(IconKind::Idle, IconKind::Working));
        assert!(restarts_clock(IconKind::Working, IconKind::Ready));
        assert!(restarts_clock(IconKind::Ready, IconKind::Recording));
    }

    use super::*;

    use eco_core::UserError;

    fn ready(text: &str) -> DictationState {
        DictationState::Ready {
            text: text.to_string(),
        }
    }

    fn labels(entries: &[MenuEntry]) -> Vec<String> {
        entries
            .iter()
            .map(|entry| match entry {
                MenuEntry::Item { label, .. } => (*label).to_string(),
                MenuEntry::Separator => "---".to_string(),
            })
            .collect()
    }

    fn item(entries: &[MenuEntry], action: MenuAction) -> (String, bool) {
        entries
            .iter()
            .find_map(|entry| match entry {
                MenuEntry::Item {
                    label,
                    enabled,
                    action: found,
                } if *found == action => Some(((*label).to_string(), *enabled)),
                _ => None,
            })
            .unwrap_or_else(|| panic!("falta la acción {action:?}"))
    }

    #[test]
    fn every_dictation_state_maps_to_its_icon() {
        assert_eq!(icon_kind(&DictationState::Idle), IconKind::Idle);
        assert_eq!(icon_kind(&DictationState::Recording), IconKind::Recording);
        assert_eq!(
            icon_kind(&DictationState::Reconnecting),
            IconKind::Recording
        );
        assert_eq!(
            icon_kind(&DictationState::WaitingForModel),
            IconKind::Working
        );
        assert_eq!(
            icon_kind(&DictationState::Transcribing { progress: 40 }),
            IconKind::Working
        );
        assert_eq!(icon_kind(&ready("hola")), IconKind::Ready);
        assert_eq!(
            icon_kind(&DictationState::Error {
                error: UserError::ModelMissing,
                can_retry: false,
            }),
            IconKind::Error
        );
    }

    #[test]
    fn colours_follow_the_state() {
        assert_eq!(IconKind::Idle.color(), "#c9ccd1");
        assert_eq!(IconKind::Recording.color(), "#ff3b4e");
        // L21: cyan end of the logo gradient, so working never reads as the
        // green check (or as "listening").
        assert_eq!(IconKind::Working.color(), "#3ee8ff");
        assert_eq!(IconKind::Ready.color(), "#3fb950");
        assert_eq!(IconKind::Error.color(), "#ff3b4e");
    }

    #[test]
    fn the_ready_check_lasts_three_seconds_then_rest() {
        assert_eq!(shown_kind(IconKind::Ready, Duration::ZERO), IconKind::Ready);
        assert_eq!(
            shown_kind(IconKind::Ready, Duration::from_millis(2999)),
            IconKind::Ready
        );
        assert_eq!(shown_kind(IconKind::Ready, READY_HOLD), IconKind::Idle);
        // Only «ready» expires: recording and errors stay on screen.
        assert_eq!(
            shown_kind(IconKind::Recording, Duration::from_secs(60)),
            IconKind::Recording
        );
        assert_eq!(
            shown_kind(IconKind::Working, Duration::from_secs(60)),
            IconKind::Working
        );
    }

    #[test]
    fn only_working_animates_four_frames() {
        assert_eq!(frame_count(IconKind::Working), 4);
        for kind in [
            IconKind::Idle,
            IconKind::Recording,
            IconKind::Ready,
            IconKind::Error,
        ] {
            assert_eq!(frame_count(kind), 1, "{kind:?}");
        }
    }

    #[test]
    fn frames_advance_every_150_ms_and_loop() {
        let working = IconKind::Working;
        assert_eq!(frame_at(working, Duration::ZERO), 0);
        assert_eq!(frame_at(working, Duration::from_millis(149)), 0);
        assert_eq!(frame_at(working, Duration::from_millis(150)), 1);
        assert_eq!(frame_at(working, Duration::from_millis(300)), 2);
        assert_eq!(frame_at(working, Duration::from_millis(450)), 3);
        assert_eq!(frame_at(working, Duration::from_millis(600)), 0);
        // A still icon never changes frame.
        assert_eq!(frame_at(IconKind::Idle, Duration::from_secs(10)), 0);
    }

    #[test]
    fn the_glyph_is_tinted_and_has_no_placeholders_left() {
        let svg = icon_svg(IconKind::Recording, 0);
        assert!(!svg.contains("currentColor"), "{svg}");
        assert!(!svg.contains("{{"), "{svg}");
        assert!(svg.contains(RECORDING_COLOR), "{svg}");
    }

    #[test]
    fn recording_shows_the_dot_and_rest_does_not() {
        let dot = (51, 13);
        let recording = render_argb32(&icon_svg(IconKind::Recording, 0), 64).expect("recording");
        let idle = render_argb32(&icon_svg(IconKind::Idle, 0), 64).expect("idle");
        let alpha_at = |argb: &[u8], (x, y): (usize, usize)| argb[(y * 64 + x) * 4];
        assert!(alpha_at(&recording, dot) > 200, "el punto rojo se dibuja");
        assert_eq!(alpha_at(&idle, dot), 0, "en reposo no hay punto");
    }

    #[test]
    fn working_waves_radiate_from_the_microphone() {
        // S9/L15 «A · Ondas»: no waves, inner arcs, inner + outer, outer only.
        let alpha_at = |argb: &[u8], (x, y): (usize, usize)| argb[(y * 64 + x) * 4];
        let inner = (12, 20);
        let outer = (3, 20);
        let frames: Vec<Vec<u8>> = (0..4)
            .map(|frame| render_argb32(&icon_svg(IconKind::Working, frame), 64).expect("frame"))
            .collect();
        let seen = |frame: usize, at| alpha_at(&frames[frame], at) > 200;
        assert!(!seen(0, inner) && !seen(0, outer), "frame 0 sin ondas");
        assert!(seen(1, inner) && !seen(1, outer), "frame 1 onda interior");
        assert!(seen(2, inner) && seen(2, outer), "frame 2 las dos ondas");
        assert!(!seen(3, inner) && seen(3, outer), "frame 3 onda exterior");
        // Mirrored on the right side.
        assert!(seen(2, (64 - 1 - 12, 20)) && seen(2, (64 - 1 - 3, 20)));
    }
    #[test]
    fn argb32_keeps_opaque_pixels_in_network_order() {
        let argb = to_argb32(&[255, 0, 0, 255, 0, 255, 0, 255]);
        assert_eq!(argb, vec![255, 255, 0, 0, 255, 0, 255, 0]);
    }

    #[test]
    fn argb32_unpremultiplies_translucent_pixels() {
        // tiny-skia multiplies every channel by the alpha: half-transparent white.
        let argb = to_argb32(&[128, 128, 128, 128]);
        assert_eq!(argb[0], 128);
        assert!(argb[1] >= 254, "rojo sin premultiplicar: {argb:?}");
        assert!(argb[2] >= 254, "verde sin premultiplicar: {argb:?}");
        assert!(argb[3] >= 254, "azul sin premultiplicar: {argb:?}");
        // A fully transparent pixel has no colour at all.
        assert_eq!(to_argb32(&[10, 20, 30, 0]), vec![0, 0, 0, 0]);
    }

    #[test]
    fn a_half_transparent_svg_keeps_its_colour() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="2" height="2" viewBox="0 0 2 2"><rect width="2" height="2" fill="#ffffff" fill-opacity="0.5"/></svg>"##;
        let argb = render_argb32(svg, 2).expect("render");
        let pixel = &argb[0..4];
        assert!((127..=128).contains(&pixel[0]), "{pixel:?}");
        assert!(
            pixel[1] >= 254 && pixel[2] >= 254 && pixel[3] >= 254,
            "{pixel:?}"
        );
    }

    #[test]
    fn straight_rgba_keeps_opaque_pixels_in_rgba_order() {
        let rgba = to_straight_rgba(&[255, 0, 0, 255, 0, 255, 0, 255]);
        assert_eq!(rgba, vec![255, 0, 0, 255, 0, 255, 0, 255]);
    }

    #[test]
    fn straight_rgba_unpremultiplies_translucent_pixels() {
        let rgba = to_straight_rgba(&[128, 128, 128, 128]);
        assert_eq!(rgba[3], 128);
        assert!(rgba[..3].iter().all(|&c| c >= 254), "{rgba:?}");
        // A fully transparent pixel has no colour at all.
        assert_eq!(to_straight_rgba(&[10, 20, 30, 0]), vec![0, 0, 0, 0]);
    }

    #[test]
    fn straight_rgba_and_argb32_describe_the_same_pixels() {
        let svg = icon_svg(IconKind::Recording, 0);
        let rgba = render_rgba(&svg, 32).expect("rgba");
        let argb = render_argb32(&svg, 32).expect("argb");
        assert_eq!(rgba.len(), 32 * 32 * 4);
        assert_eq!(rgba.len(), argb.len());
        let (straight_pixels, _) = rgba.as_chunks::<4>();
        let (network_pixels, _) = argb.as_chunks::<4>();
        for (straight, network) in straight_pixels.iter().zip(network_pixels) {
            assert_eq!(
                [straight[3], straight[0], straight[1], straight[2]],
                [network[0], network[1], network[2], network[3]]
            );
        }
        // The glyph is drawn: something opaque exists, and so does transparency.
        assert!(straight_pixels.iter().any(|pixel| pixel[3] == 255));
        assert!(straight_pixels.iter().any(|pixel| pixel[3] == 0));
    }

    #[test]
    fn a_half_transparent_svg_keeps_its_straight_colour() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="2" height="2" viewBox="0 0 2 2"><rect width="2" height="2" fill="#ffffff" fill-opacity="0.5"/></svg>"##;
        let rgba = render_rgba(svg, 2).expect("render");
        assert!((127..=128).contains(&rgba[3]), "{rgba:?}");
        assert!(rgba[..3].iter().all(|&c| c >= 254), "{rgba:?}");
        assert_eq!(render_rgba("not an svg", 2), None);
    }

    #[test]
    fn menu_ids_round_trip_for_every_action() {
        let actions = [
            MenuAction::Toggle,
            MenuAction::OpenTranscript,
            MenuAction::Copy,
            MenuAction::OpenHistory,
            MenuAction::OpenSettings,
            MenuAction::Quit,
        ];
        let mut seen = Vec::new();
        for action in actions {
            let id = menu_id(action);
            assert_eq!(menu_action(id), Some(action), "{id}");
            assert!(!seen.contains(&id), "id repetido: {id}");
            seen.push(id);
        }
        assert_eq!(menu_action("desconocido"), None);
        assert_eq!(menu_action(""), None);
    }

    #[test]
    fn every_menu_line_has_an_id() {
        let entries = menu_entries(&ready("hola"));
        for entry in entries {
            if let MenuEntry::Item { action, .. } = entry {
                assert_eq!(menu_action(menu_id(action)), Some(action));
            }
        }
    }

    #[test]
    fn menu_actions_send_the_same_ui_commands_as_the_indicator() {
        assert_eq!(menu_ui_command(MenuAction::Toggle), None);
        assert_eq!(
            menu_ui_command(MenuAction::OpenTranscript),
            Some(UiCommand::OpenTranscript)
        );
        assert_eq!(menu_ui_command(MenuAction::Copy), Some(UiCommand::Copy));
        assert_eq!(
            menu_ui_command(MenuAction::OpenHistory),
            Some(UiCommand::OpenHistory)
        );
        assert_eq!(
            menu_ui_command(MenuAction::OpenSettings),
            Some(UiCommand::OpenSettings)
        );
        assert_eq!(menu_ui_command(MenuAction::Quit), Some(UiCommand::Quit));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pixmaps_are_offered_in_every_size() {
        let icons = icon_pixmaps(IconKind::Recording, 0);
        assert_eq!(icons.len(), ICON_SIZES.len());
        for (icon, size) in icons.iter().zip(ICON_SIZES) {
            assert_eq!(icon.width, size);
            assert_eq!(icon.height, size);
            assert_eq!(icon.data.len(), (size * size * 4) as usize);
        }
    }

    #[test]
    fn ui_commands_name_the_section_they_open() {
        assert_eq!(
            UiCommand::OpenTranscript.section(),
            Some(UiSection::Transcript)
        );
        assert_eq!(UiCommand::OpenHistory.section(), Some(UiSection::History));
        assert_eq!(UiCommand::OpenSettings.section(), Some(UiSection::Settings));
        // Copy and quit do not open a window.
        assert_eq!(UiCommand::Copy.section(), None);
        assert_eq!(UiCommand::Quit.section(), None);
        // A double click opens the window on whatever section is selected.
        assert_eq!(UiCommand::OpenWindow.section(), None);
    }

    #[test]
    fn only_section_and_window_commands_present_the_window() {
        assert!(UiCommand::OpenWindow.presents_window());
        assert!(UiCommand::OpenTranscript.presents_window());
        assert!(UiCommand::OpenHistory.presents_window());
        assert!(UiCommand::OpenSettings.presents_window());
        assert!(!UiCommand::Copy.presents_window());
        assert!(!UiCommand::Quit.presents_window());
    }

    #[cfg(target_os = "linux")]
    fn test_tray() -> (EcoTray, Receiver<DriverCommand>, Receiver<UiCommand>) {
        let (commands, command_rx) = flume::unbounded();
        let (ui, ui_rx) = flume::unbounded();
        let tray = EcoTray {
            state: DictationState::Idle,
            kind: IconKind::Idle,
            frame: 0,
            images: Images::new(IconKind::Idle),
            commands,
            ui,
        };
        (tray, command_rx, ui_rx)
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn double_click_opens_the_window_without_recording() {
        use ksni::Tray;
        let (mut tray, commands, ui) = test_tray();
        Tray::activate(&mut tray, 0, 0);
        assert_eq!(ui.try_recv().ok(), Some(UiCommand::OpenWindow));
        assert!(commands.try_recv().is_err(), "el doble clic ya no graba");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn middle_click_does_nothing() {
        use ksni::Tray;
        let (mut tray, commands, ui) = test_tray();
        Tray::secondary_activate(&mut tray, 0, 0);
        assert!(commands.try_recv().is_err());
        assert!(ui.try_recv().is_err());
    }

    #[test]
    fn the_check_waits_until_working_was_visible() {
        // S9: a fast transcription still shows the moving icon for WORKING_HOLD.
        assert!(holds_working(
            IconKind::Working,
            IconKind::Ready,
            Duration::from_millis(200)
        ));
        assert!(!holds_working(
            IconKind::Working,
            IconKind::Ready,
            WORKING_HOLD
        ));
        // Only the check waits: errors and a new recording show at once.
        assert!(!holds_working(
            IconKind::Working,
            IconKind::Error,
            Duration::ZERO
        ));
        assert!(!holds_working(
            IconKind::Working,
            IconKind::Recording,
            Duration::ZERO
        ));
        assert!(!holds_working(
            IconKind::Idle,
            IconKind::Ready,
            Duration::ZERO
        ));
        assert!(
            WORKING_HOLD >= FRAME_INTERVAL * 6,
            "al menos un par de ciclos"
        );
    }

    #[test]
    fn working_is_the_full_microphone() {
        // L14: "Lo del micrófono verde me gustaba" — the whole glyph, stand
        // included, in the brand cyan (L21); waves never appear at rest.
        let alpha_at = |argb: &[u8], (x, y): (usize, usize)| argb[(y * 64 + x) * 4];
        let stand = (32, 52);
        for frame in 0..frame_count(IconKind::Working) {
            let working = render_argb32(&icon_svg(IconKind::Working, frame), 64).expect("working");
            assert!(alpha_at(&working, stand) > 200, "frame {frame} con pie");
        }
        let idle = render_argb32(&icon_svg(IconKind::Idle, 0), 64).expect("idle");
        let recording = render_argb32(&icon_svg(IconKind::Recording, 0), 64).expect("recording");
        assert_eq!(alpha_at(&idle, (3, 20)), 0, "en reposo no hay ondas");
        assert_eq!(alpha_at(&recording, (12, 20)), 0, "grabando no hay ondas");
    }
    #[test]
    fn menu_starts_with_the_toggle_for_the_state() {
        assert_eq!(labels(&menu_entries(&DictationState::Idle))[0], "Grabar");
        assert_eq!(
            labels(&menu_entries(&DictationState::Recording))[0],
            "Detener"
        );
        assert_eq!(
            labels(&menu_entries(&DictationState::Reconnecting))[0],
            "Detener"
        );
        assert!(item(&menu_entries(&DictationState::Idle), MenuAction::Toggle).1);
        assert!(
            item(
                &menu_entries(&DictationState::Recording),
                MenuAction::Toggle
            )
            .1
        );
        // Starting a recording while the model works would only be a notice.
        for state in [
            DictationState::WaitingForModel,
            DictationState::Transcribing { progress: 10 },
        ] {
            assert_eq!(labels(&menu_entries(&state))[0], "Grabar");
            assert!(!item(&menu_entries(&state), MenuAction::Toggle).1);
        }
    }

    #[test]
    fn menu_has_the_agreed_order_and_ends_with_quit() {
        assert_eq!(
            labels(&menu_entries(&ready("hola"))),
            vec![
                "Grabar",
                "Ver transcripción",
                "Copiar",
                "Historial",
                "Ajustes",
                "---",
                "Salir",
            ]
        );
        assert_eq!(
            menu_entries(&DictationState::Recording).last(),
            Some(&MenuEntry::Item {
                label: "Salir",
                enabled: true,
                action: MenuAction::Quit,
            })
        );
    }

    #[test]
    fn copy_and_transcript_need_text() {
        for state in [DictationState::Idle, DictationState::Recording, ready("  ")] {
            let entries = menu_entries(&state);
            assert!(!item(&entries, MenuAction::OpenTranscript).1);
            assert!(!item(&entries, MenuAction::Copy).1);
            // History and settings always open.
            assert!(item(&entries, MenuAction::OpenHistory).1);
            assert!(item(&entries, MenuAction::OpenSettings).1);
        }
        let entries = menu_entries(&ready("hola"));
        assert!(item(&entries, MenuAction::OpenTranscript).1);
        assert!(item(&entries, MenuAction::Copy).1);
    }

    /// Replays a dictation through the clock the way `run_indicator` drives it:
    /// state updates, the wake-ups the thread asks for and every icon push.
    struct Replay {
        base: Instant,
        now: Instant,
        clock: IconClock,
        /// `(when, kind, frame)` of each push, relative to the start.
        pushes: Vec<(Duration, IconKind, usize)>,
    }

    impl Replay {
        fn new() -> Self {
            let base = Instant::now();
            Self {
                base,
                now: base,
                clock: IconClock::new(base),
                pushes: Vec::new(),
            }
        }

        /// Time since the start of the replay.
        fn at(&self) -> Duration {
            self.now.saturating_duration_since(self.base)
        }

        /// The icon the bar was last told to draw at `when`, if it was told.
        fn kind_at(&self, when: Duration) -> Option<IconKind> {
            self.pushes
                .iter()
                .rev()
                .find(|(at, _, _)| *at <= when)
                .map(|(_, kind, _)| *kind)
        }

        /// A driver state update, followed by the push it allows.
        fn state(&mut self, state: DictationState) {
            self.clock.on_state(icon_kind(&state), self.now);
            self.push();
        }

        /// The scheduler woke the thread late: the clock jumps over the waits it
        /// asked for, as a busy host or a suspend would (R3-001).
        fn wake_late(&mut self, span: Duration) {
            self.now += span;
            self.push();
        }

        /// Runs the thread's loop for `span`, honouring the waits it asks for.
        fn run_for(&mut self, span: Duration) {
            let end = self.now + span;
            for _ in 0..10_000 {
                let Some(wait) = self.clock.wait(self.now) else {
                    break;
                };
                let next = self.now + wait;
                if next > end {
                    break;
                }
                self.now = next;
                self.push();
            }
            self.now = end;
            self.push();
        }

        fn push(&mut self) {
            if let Some((kind, frame)) = self.clock.push(self.now) {
                // The fake item takes every update, like `run_indicator` when
                // `Handle::update` answers (R4-001).
                self.clock.confirm(true);
                self.pushes.push((self.at(), kind, frame));
            }
        }

        /// The frames of one kind, in the order they were pushed.
        fn frames_of(&self, kind: IconKind) -> Vec<(Duration, usize)> {
            self.pushes
                .iter()
                .filter(|(_, pushed, _)| *pushed == kind)
                .map(|(at, _, frame)| (*at, *frame))
                .collect()
        }
    }

    /// The dictation of L14: 146 s of audio and 5.28 s of transcription, with a
    /// progress update every ~100 ms while the GPU works.
    fn long_transcription() -> Replay {
        let mut replay = Replay::new();
        replay.state(DictationState::Recording);
        replay.run_for(Duration::from_secs(5));
        replay.state(DictationState::WaitingForModel);
        for progress in 1..=53u8 {
            replay.run_for(Duration::from_millis(100));
            replay.state(DictationState::Transcribing { progress });
        }
        replay
    }

    #[test]
    fn a_long_transcription_ends_with_the_check_for_three_seconds() {
        // S10 (L14): the check shows after every dictation, however long it was,
        // instead of jumping from the moving icon back to the gray glyph.
        let mut replay = long_transcription();
        let ready_at = replay.at();
        replay.state(ready("hola"));
        replay.run_for(Duration::from_secs(5));

        // The check is on screen right after the transcription (at most one
        // quiet gap later) and stays for just under three seconds.
        assert_eq!(
            replay.kind_at(ready_at + QUIET_GAP),
            Some(IconKind::Ready),
            "el check no se ve tras una transcripción larga"
        );
        assert_eq!(
            replay.kind_at(ready_at + Duration::from_millis(2900)),
            Some(IconKind::Ready)
        );
        // Then the gray glyph comes back.
        assert_eq!(
            replay.kind_at(ready_at + Duration::from_secs(4)),
            Some(IconKind::Idle)
        );
        // And the moving icon was really moving before the check.
        let frames: Vec<usize> = replay
            .frames_of(IconKind::Working)
            .into_iter()
            .map(|(_, frame)| frame)
            .collect();
        assert!(frames.len() > 8, "frames: {frames:?}");
        assert!(
            frames.contains(&0) && frames.contains(&3),
            "frames: {frames:?}"
        );
    }

    #[test]
    fn a_short_transcription_shows_the_moving_icon_before_the_check() {
        // S9: a fast transcription still shows the moving icon for WORKING_HOLD,
        // and only then the check.
        let mut replay = Replay::new();
        replay.state(DictationState::Recording);
        replay.run_for(Duration::from_secs(2));
        let working_at = replay.at();
        replay.state(DictationState::WaitingForModel);
        replay.run_for(Duration::from_millis(300));
        replay.state(DictationState::Transcribing { progress: 60 });
        let ready_at = replay.at();
        replay.state(ready("hola"));
        replay.run_for(Duration::from_secs(6));

        assert_eq!(
            replay.kind_at(working_at + Duration::from_millis(1100)),
            Some(IconKind::Working)
        );
        assert_eq!(
            replay.kind_at(working_at + WORKING_HOLD + QUIET_GAP + Duration::from_millis(100)),
            Some(IconKind::Ready)
        );
        assert_eq!(
            replay.kind_at(ready_at + Duration::from_secs(5)),
            Some(IconKind::Idle)
        );
    }

    #[test]
    fn the_model_load_and_the_transcription_share_one_animation() {
        // S2: waiting for the model and transcribing look the same, and progress
        // updates keep the animation cycling instead of restarting it.
        let mut replay = Replay::new();
        replay.state(DictationState::Recording);
        // The model starts while the bar still has to read the recording frame,
        // so the swap really waits for the quiet gap (R2-001).
        replay.run_for(Duration::from_millis(200));
        replay.state(DictationState::WaitingForModel);
        replay.run_for(Duration::from_millis(400));
        replay.state(DictationState::Transcribing { progress: 1 });
        replay.run_for(Duration::from_millis(150));
        replay.state(DictationState::Transcribing { progress: 2 });
        replay.run_for(Duration::from_millis(1500));

        let frames = replay.frames_of(IconKind::Working);
        // The animation starts with the moving icon and keeps cycling through the
        // progress updates instead of jumping back to the first frame.
        //
        // R2-001: the recording frame went out at the start, so the bar is quiet
        // again at QUIET_GAP — later than the state that asks for the animation.
        assert_eq!(
            frames.first().map(|(at, _)| *at),
            Some(QUIET_GAP),
            "el icono en movimiento no esperó al silencio de la barra"
        );
        assert_eq!(
            frames
                .iter()
                .take(5)
                .map(|(_, frame)| *frame)
                .collect::<Vec<_>>(),
            vec![0, 1, 2, 3, 0],
            "la actualización de progreso reinició la animación"
        );

        // And the check follows once the transcription is done.
        let ready_at = replay.at();
        replay.state(ready("hola"));
        replay.run_for(Duration::from_secs(4));
        assert_eq!(replay.kind_at(ready_at + QUIET_GAP), Some(IconKind::Ready));
        assert_eq!(
            replay.kind_at(ready_at + Duration::from_secs(4)),
            Some(IconKind::Idle)
        );
    }

    #[test]
    fn a_new_recording_does_not_wait_for_the_check() {
        // S2: only the check waits; the new recording still waits for the quiet
        // gap the bar needs (QUIET_GAP), but never for the check.
        let mut replay = Replay::new();
        replay.state(DictationState::Recording);
        replay.run_for(Duration::from_secs(1));
        replay.state(DictationState::WaitingForModel);
        replay.run_for(Duration::from_secs(2));
        let ready_at = replay.at();
        replay.state(ready("hola"));
        replay.run_for(Duration::from_millis(500));
        let recording_at = replay.at();
        replay.state(DictationState::Recording);
        replay.run_for(Duration::from_secs(1));

        assert_eq!(
            replay.kind_at(recording_at + QUIET_GAP),
            Some(IconKind::Recording)
        );
        // The check never comes back once the new recording started.
        assert!(
            replay
                .pushes
                .iter()
                .filter(|(at, _, _)| *at >= recording_at)
                .all(|(_, kind, _)| *kind == IconKind::Recording),
            "pushes: {:?}",
            replay.pushes
        );
        assert!(ready_at < recording_at);
    }

    #[test]
    fn a_repeated_ready_does_not_cut_the_check_short() {
        // The driver may report the same state again; the check keeps its time.
        let mut replay = Replay::new();
        replay.state(DictationState::Recording);
        replay.run_for(Duration::from_secs(1));
        replay.state(DictationState::WaitingForModel);
        replay.run_for(Duration::from_secs(2));
        let ready_at = replay.at();
        replay.state(ready("hola"));
        replay.run_for(Duration::from_secs(2));
        replay.state(ready("hola"));
        replay.run_for(Duration::from_secs(4));

        assert_eq!(
            replay.kind_at(ready_at + Duration::from_millis(2900)),
            Some(IconKind::Ready),
            "el segundo «ready» recortó el check"
        );
        // R4-002: the repeated ready re-pushes the check (it may have been
        // dropped), so its full hold runs from that push, 2 s after the first.
        assert_eq!(
            replay.kind_at(ready_at + Duration::from_millis(4900)),
            Some(IconKind::Ready)
        );
        assert_eq!(
            replay.kind_at(ready_at + Duration::from_millis(5400)),
            Some(IconKind::Idle)
        );
    }

    #[test]
    fn the_check_waits_for_a_quiet_bar() {
        // S10 (L14): ubuntu-appindicators only re-reads the pixmap when a NewIcon
        // arrives and merges the ones that arrive while it is still reading, so
        // the last signal of a burst is lost. A still icon pushed right behind
        // the animation frames never reached the bar: the check has to wait for
        // a quiet moment.
        let mut replay = long_transcription();
        let ready_at = replay.at();
        replay.state(ready("hola"));
        // The thread wakes up when the bar has been quiet long enough.
        replay.run_for(QUIET_GAP);

        let pushed_at = replay.pushes.last().map(|(at, kind, _)| (*at, *kind));
        assert_eq!(pushed_at.map(|(_, kind)| kind), Some(IconKind::Ready));
        let pushed_at = replay
            .pushes
            .last()
            .map(|(at, _, _)| *at)
            .filter(|at| *at >= ready_at);
        let last_frame = replay
            .pushes
            .iter()
            .rev()
            .find(|(_, kind, _)| *kind == IconKind::Working)
            .map(|(at, _, _)| *at);

        // The check does not ride on the last animation frame: the bar needs a
        // real pause to read it (its own minimum, so a zero gap cannot make this
        // assertion vacuous).
        let quiet_enough = Duration::from_millis(300);
        assert!(
            matches!((pushed_at, last_frame), (Some(pushed), Some(frame)) if pushed.saturating_sub(frame) >= quiet_enough),
            "el check se empujó en {pushed_at:?}, el último frame en {last_frame:?}"
        );
        // ...and does not wait longer than the quiet gap.
        assert!(
            pushed_at.is_some_and(|at| at <= ready_at + QUIET_GAP),
            "el check se empujó en {pushed_at:?}"
        );
    }

    #[test]
    fn a_late_wake_still_shows_the_check_for_ready_hold() {
        // R3-001: the check lasts READY_HOLD from the push that really drew it.
        // A late wake lands well after the quiet gap the thread asked for, so a
        // hold measured from the requested time would cut the check short.
        let mut replay = Replay::new();
        replay.state(DictationState::Recording);
        replay.run_for(Duration::from_secs(1));
        replay.state(DictationState::WaitingForModel);
        replay.run_for(Duration::from_secs(2));
        replay.state(ready("hola"));
        // The thread asked for the quiet gap and woke up a second late.
        replay.wake_late(Duration::from_secs(1));

        let pushed_at = replay
            .pushes
            .iter()
            .rev()
            .find(|(_, kind, _)| *kind == IconKind::Ready)
            .map(|(at, _, _)| *at)
            .expect("el check no llegó a la barra");
        assert_eq!(
            pushed_at,
            replay.at(),
            "el check se empujó en la vigilia tardía"
        );
        replay.run_for(READY_HOLD - Duration::from_millis(100));
        assert_eq!(
            replay.kind_at(pushed_at + READY_HOLD - Duration::from_millis(100)),
            Some(IconKind::Ready),
            "la vigilia tardía recortó el check"
        );
        replay.run_for(Duration::from_millis(200));
        assert_eq!(
            replay.kind_at(pushed_at + READY_HOLD + Duration::from_millis(100)),
            Some(IconKind::Idle)
        );
    }

    #[test]
    fn a_late_wake_still_shows_the_moving_icon_for_working_hold() {
        // R3-001: WORKING_HOLD runs from the push that drew the moving icon. A
        // late wake may push it long after the requested time; a hold measured
        // from the request would let the check skip the animation.
        let mut replay = Replay::new();
        replay.state(DictationState::Recording);
        replay.run_for(Duration::from_millis(200));
        replay.state(DictationState::WaitingForModel);
        // The thread asked for the quiet gap and woke up two seconds late.
        replay.wake_late(Duration::from_secs(2));
        let working_at = replay.at();
        assert_eq!(
            replay.pushes.last().map(|(at, kind, _)| (*at, *kind)),
            Some((working_at, IconKind::Working)),
            "el icono en movimiento no se empujó en la vigilia tardía"
        );

        // A ready right after that late push still keeps the moving icon for
        // WORKING_HOLD counted from its push.
        replay.state(ready("hola"));
        replay.run_for(WORKING_HOLD - Duration::from_millis(100));
        assert!(
            replay
                .pushes
                .iter()
                .filter(|(at, _, _)| *at >= working_at)
                .all(|(_, kind, _)| *kind == IconKind::Working),
            "el check se adelantó al icono en movimiento: {:?}",
            replay.pushes
        );
        replay.run_for(QUIET_GAP + Duration::from_millis(200));
        assert_eq!(
            replay.kind_at(working_at + WORKING_HOLD + QUIET_GAP + Duration::from_millis(100)),
            Some(IconKind::Ready)
        );
    }

    #[test]
    fn a_repeated_still_state_repairs_a_dropped_push() {
        // R4-001: the bar can drop a NewIcon (L18) and a push is only a request,
        // so repeating the same still state must push the icon again instead of
        // leaving the bar on the previous glyph.
        let base = Instant::now();
        let mut clock = IconClock::new(base);
        let at = base + Duration::from_secs(1);
        clock.on_state(IconKind::Ready, at);
        assert_eq!(clock.push(at), Some((IconKind::Ready, 0)));
        // The driver reports the same ready again: the check goes out once more.
        let again = at + Duration::from_millis(400);
        clock.on_state(IconKind::Ready, again);
        assert_eq!(
            clock.push(again),
            Some((IconKind::Ready, 0)),
            "un «ready» repetido no repara el check perdido"
        );
    }

    #[test]
    fn a_repaired_check_keeps_its_full_hold() {
        // R4-002: the first check push was accepted by ksni but dropped by the
        // bar; the repair near the end of its hold must restart READY_HOLD, or the
        // repaired check only flashes.
        let base = Instant::now();
        let mut clock = IconClock::new(base);
        let at = base + Duration::from_secs(1);
        clock.on_state(IconKind::Ready, at);
        assert_eq!(clock.push(at), Some((IconKind::Ready, 0)));
        clock.confirm(true);
        let repair = at + READY_HOLD - Duration::from_millis(200);
        clock.on_state(IconKind::Ready, repair);
        assert_eq!(clock.push(repair), Some((IconKind::Ready, 0)));
        clock.confirm(true);
        let later = repair + READY_HOLD - Duration::from_millis(100);
        assert_eq!(
            clock.tick(later).0,
            IconKind::Ready,
            "el check reparado solo parpadeó"
        );
        assert_eq!(clock.tick(repair + READY_HOLD).0, IconKind::Idle);
    }

    #[test]
    fn a_push_the_bar_never_took_is_retried() {
        // R4-001: `Handle::update` is the only answer ksni gives, so a frame it
        // did not take stays unsent and goes out again once the bar had its quiet
        // gap instead of leaving the previous glyph on screen.
        let base = Instant::now();
        let mut clock = IconClock::new(base);
        let at = base + Duration::from_secs(1);
        clock.on_state(IconKind::Ready, at);
        assert_eq!(clock.push(at), Some((IconKind::Ready, 0)));
        clock.confirm(false);
        // Right away the bar still needs its pause, and the thread is told to
        // wake up exactly when the gap is over.
        assert_eq!(clock.push(at + Duration::from_millis(100)), None);
        assert_eq!(
            clock.wait(at + Duration::from_millis(100)),
            Some(QUIET_GAP - Duration::from_millis(100))
        );
        assert_eq!(clock.push(at + QUIET_GAP), Some((IconKind::Ready, 0)));
        clock.confirm(true);
        // Taken: the same frame is not offered again, so the retry cannot loop.
        assert_eq!(clock.push(at + QUIET_GAP), None);
    }

    #[test]
    fn a_repaired_icon_waits_for_the_quiet_gap() {
        // R4-001: the repeat is pushed once and only after the quiet gap, so a
        // driver stuck on the same state cannot turn the repair into a loop.
        let base = Instant::now();
        let mut clock = IconClock::new(base);
        let at = base + Duration::from_secs(1);
        clock.on_state(IconKind::Ready, at);
        assert_eq!(clock.push(at), Some((IconKind::Ready, 0)));
        clock.confirm(true);
        clock.on_state(IconKind::Ready, at);
        assert_eq!(
            clock.push(at + Duration::from_millis(100)),
            None,
            "la repetición no esperó al silencio de la barra"
        );
        assert_eq!(
            clock.wait(at + Duration::from_millis(100)),
            Some(QUIET_GAP - Duration::from_millis(100))
        );
        assert_eq!(clock.push(at + QUIET_GAP), Some((IconKind::Ready, 0)));
        clock.confirm(true);
        assert_eq!(clock.push(at + QUIET_GAP), None);
    }

    #[test]
    fn a_repeated_rest_state_never_wakes_the_thread() {
        // R4-001: the item is already registered with the rest glyph, so a
        // repeated idle state must not arm a repair that would wake the thread
        // forever looking for a push that is not needed.
        let base = Instant::now();
        let mut clock = IconClock::new(base);
        clock.on_state(IconKind::Idle, base);
        assert_eq!(clock.push(base), None);
        assert_eq!(
            clock.wait(base),
            None,
            "el hilo no puede quedar en vigilia continua"
        );
    }

    #[test]
    fn only_the_check_and_the_error_are_repaired() {
        // L23 R4-001/R2-002: after a dictation the rest (and recording) glyph
        // stays on screen for long, so repeating those states must not re-push
        // them every quiet gap; only the short-lived check and the error are.
        let base = Instant::now();
        let mut clock = IconClock::new(base);
        let at = base + Duration::from_secs(1);
        clock.on_state(IconKind::Recording, at);
        assert_eq!(clock.push(at), Some((IconKind::Recording, 0)));
        clock.confirm(true);
        let again = at + Duration::from_secs(1);
        clock.on_state(IconKind::Recording, again);
        assert_eq!(clock.push(again), None, "la grabación no se repara");
        assert_eq!(clock.wait(again), None, "sin vigilia por un estado quieto");
    }

    #[test]
    fn only_a_new_icon_kind_is_logged() {
        // S10: one line per shown icon, not one per animation frame.
        assert!(first_of_kind(None, IconKind::Idle));
        assert!(!first_of_kind(Some(IconKind::Working), IconKind::Working));
        assert!(first_of_kind(Some(IconKind::Working), IconKind::Ready));
        assert!(first_of_kind(Some(IconKind::Ready), IconKind::Idle));
    }
}
