//! The editor's only connection to the plugin: a thread-safe control and
//! telemetry port implemented by each adapter.

use mut_core::engine::Meter;
use mut_core::params::{ParamId, Patch};
use mut_core::rt::{SharedMeter, SharedParams, TelemetryRing};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Mutex;

/// What the editor may ask of the plugin it belongs to.
///
/// Every method may be called from the editor's UI thread, which on X11 is
/// not the host's main thread, so implementations must be thread-safe and
/// must only *enqueue* work that has thread requirements (host callbacks,
/// audio-thread delivery).
pub trait HostPort: Send + Sync {
    /// Current plain value as the plugin knows it, including changes that
    /// came from host automation or a state restore.
    fn param(&self, id: ParamId) -> f64;
    /// The user starts changing `id` in the editor. `false`: the plugin
    /// cannot take the gesture right now (its edit queue is full); the
    /// editor must not send values or an end for it.
    fn begin(&self, id: ParamId) -> bool;
    /// New plain value from the editor, inside a begun gesture.
    fn set(&self, id: ParamId, plain: f64);
    /// The gesture is complete.
    fn end(&self, id: ParamId);
    /// Replaces the whole patch from the editor (a factory or user preset,
    /// "restore defaults"). The patch is canonical. The plugin applies it as
    /// one coherent set at one block boundary, exactly like a host state
    /// load except that the host is told the values changed, and it must not
    /// be called while a gesture is open. `false`: the plugin could not take
    /// it and nothing changed.
    fn load_patch(&self, patch: &Patch) -> bool;
    /// Real measurements from the audio thread and their publish counter.
    /// `None`: this instance has no telemetry path to the editor (the editor
    /// says so). `Some(None)`: there is one, but no complete reading this
    /// time (the audio thread was in the middle of publishing); nothing new
    /// to show. The editor never invents meter data.
    fn meter(&self) -> Option<Option<(Meter, u32)>>;
    /// The ring of spectral frames the audio thread publishes into, if this
    /// instance has one. The editor enables it while it is open and drains
    /// it every frame; it never draws a spectrum that did not come out of it.
    fn telemetry(&self) -> Option<&TelemetryRing> {
        None
    }
    /// Sample rate the plugin is currently activated at, if it is. The
    /// editor needs it to label frequencies and to draw the transfer curve
    /// of the real map; without it those say "not active".
    fn sample_rate(&self) -> Option<f64> {
        None
    }
    /// Number of host state restores so far. A change means every value may
    /// have been replaced: an open drag is abandoned.
    fn restore_generation(&self) -> u32;
    /// Editor edits the plugin had to reject because its queue was full.
    fn rejected_edits(&self) -> u64;
    /// Reports of editor edits (gesture begin and end) the plugin dropped
    /// because the host kept refusing them. The edits themselves were applied.
    fn refused_reports(&self) -> u64 {
        0
    }
    /// The editor finished a frame and holds no lock. An adapter that has
    /// to call the host from the editor's thread does it here, never from
    /// inside `begin`/`set`/`end`: a host may call straight back into the
    /// plugin from its own callback.
    fn frame_done(&self) {}
}

/// One call the editor made on its port.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PortEvent {
    Begin(ParamId),
    Set(ParamId, f64),
    End(ParamId),
}

/// `true` if `events` is a sequence of complete gestures: every `Set` is
/// inside a `Begin`/`End` pair of its parameter, no pair is nested or left open.
pub fn well_formed(events: &[PortEvent]) -> bool {
    let mut open: Option<ParamId> = None;
    for e in events {
        match (*e, open) {
            (PortEvent::Begin(id), None) => open = Some(id),
            (PortEvent::Set(id, _), Some(o)) if id == o => {}
            (PortEvent::End(id), Some(o)) if id == o => open = None,
            _ => return false,
        }
    }
    open.is_none()
}

/// In-memory port: values live in a [`SharedParams`], calls are recorded.
/// Used by the editor's own tests and as the reference behaviour for the
/// adapters' ports.
#[derive(Debug)]
pub struct LoopbackPort {
    pub params: SharedParams,
    pub meter: Option<SharedMeter>,
    /// Present when the port was built with a meter.
    pub telemetry: Option<TelemetryRing>,
    /// What [`HostPort::sample_rate`] reports (0 = not active).
    pub sample_rate: AtomicU32,
    pub events: Mutex<Vec<PortEvent>>,
    /// Patches the editor loaded through [`HostPort::load_patch`].
    pub loads: Mutex<Vec<Patch>>,
    pub restores: AtomicU32,
    /// When set, `begin` refuses (a full edit queue).
    pub refuse: AtomicBool,
    /// When set, `set` refuses (the queue had room for a gesture's begin and
    /// end but not for its value).
    pub refuse_values: AtomicBool,
    /// When set, the meter has no complete reading (a publish in progress).
    pub meter_busy: AtomicBool,
    pub rejected: AtomicU64,
}

impl Default for LoopbackPort {
    fn default() -> Self {
        LoopbackPort::new(&Patch::default(), false)
    }
}

impl LoopbackPort {
    pub fn new(patch: &Patch, with_meter: bool) -> Self {
        LoopbackPort {
            params: SharedParams::new(patch),
            meter: with_meter.then(SharedMeter::default),
            telemetry: with_meter.then(|| TelemetryRing::new(64)),
            sample_rate: AtomicU32::new(if with_meter { 48000 } else { 0 }),
            events: Mutex::new(Vec::new()),
            loads: Mutex::new(Vec::new()),
            restores: AtomicU32::new(0),
            refuse: AtomicBool::new(false),
            refuse_values: AtomicBool::new(false),
            meter_busy: AtomicBool::new(false),
            rejected: AtomicU64::new(0),
        }
    }

    /// Recorded calls (cleared by the call).
    pub fn take_events(&self) -> Vec<PortEvent> {
        std::mem::take(&mut *self.events.lock().unwrap())
    }

    /// Simulates automation from the host.
    pub fn host_sets(&self, id: ParamId, plain: f64) {
        self.params.set(id, plain);
    }

    /// Simulates a host state restore.
    pub fn host_restores(&self, patch: &Patch) {
        self.params.set_all(patch);
        self.restores.fetch_add(1, Ordering::AcqRel);
    }
}

impl HostPort for LoopbackPort {
    fn param(&self, id: ParamId) -> f64 {
        self.params.get(id)
    }
    fn begin(&self, id: ParamId) -> bool {
        if self.refuse.load(Ordering::Relaxed) {
            self.rejected.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        self.events.lock().unwrap().push(PortEvent::Begin(id));
        true
    }
    fn set(&self, id: ParamId, plain: f64) {
        if self.refuse_values.load(Ordering::Relaxed) {
            self.rejected.fetch_add(1, Ordering::Relaxed);
            return;
        }
        self.params.set(id, plain);
        self.events.lock().unwrap().push(PortEvent::Set(id, plain));
    }
    fn end(&self, id: ParamId) {
        self.events.lock().unwrap().push(PortEvent::End(id));
    }
    fn load_patch(&self, patch: &Patch) -> bool {
        if self.refuse.load(Ordering::Relaxed) {
            self.rejected.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        self.params.set_all(patch);
        self.loads.lock().unwrap().push(*patch);
        true
    }
    fn meter(&self) -> Option<Option<(Meter, u32)>> {
        let busy = self.meter_busy.load(Ordering::Relaxed);
        self.meter.as_ref().map(|m| if busy { None } else { m.take() })
    }
    fn telemetry(&self) -> Option<&TelemetryRing> {
        self.telemetry.as_ref()
    }
    fn sample_rate(&self) -> Option<f64> {
        match self.sample_rate.load(Ordering::Relaxed) {
            0 => None,
            r => Some(r as f64),
        }
    }
    fn restore_generation(&self) -> u32 {
        self.restores.load(Ordering::Acquire)
    }
    fn rejected_edits(&self) -> u64 {
        self.rejected.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ParamId as P;

    #[test]
    fn well_formed_accepts_whole_gestures_only() {
        use PortEvent::*;
        assert!(well_formed(&[]));
        assert!(well_formed(&[Begin(P::Mix), Set(P::Mix, 0.5), Set(P::Mix, 0.6), End(P::Mix), Begin(P::Erosion), End(P::Erosion)]));
        assert!(!well_formed(&[Set(P::Mix, 0.5)]), "a value outside a gesture");
        assert!(!well_formed(&[Begin(P::Mix)]), "left open");
        assert!(!well_formed(&[Begin(P::Mix), Begin(P::Erosion), End(P::Erosion), End(P::Mix)]), "nested");
        assert!(!well_formed(&[Begin(P::Mix), Set(P::Erosion, 1.0), End(P::Mix)]), "a value of another parameter");
        assert!(!well_formed(&[End(P::Mix)]));
    }

    #[test]
    fn loopback_records_and_can_refuse() {
        let port = LoopbackPort::new(&Patch::default(), true);
        assert!(port.begin(P::Mix));
        port.set(P::Mix, 0.25);
        port.end(P::Mix);
        assert_eq!(port.param(P::Mix), 0.25);
        assert_eq!(port.take_events(), vec![PortEvent::Begin(P::Mix), PortEvent::Set(P::Mix, 0.25), PortEvent::End(P::Mix)]);
        port.refuse.store(true, Ordering::Relaxed);
        assert!(!port.begin(P::Mix));
        assert_eq!(port.rejected_edits(), 1);
        assert!(port.take_events().is_empty());
        let loaded = Patch::default().with(P::Erosion, 0.5);
        assert!(!port.load_patch(&loaded), "a refusing port takes no patch");
        assert_eq!(port.param(P::Erosion), 0.0);
        port.refuse.store(false, Ordering::Relaxed);
        assert!(port.load_patch(&loaded));
        assert_eq!((port.param(P::Erosion), port.loads.lock().unwrap().len()), (0.5, 1));
        assert_eq!(port.restore_generation(), 0, "an editor load is not a host restore");
        port.host_restores(&Patch::default());
        assert_eq!((port.restore_generation(), port.param(P::Mix)), (1, 1.0));
        assert!(port.meter().is_some() && port.telemetry().is_some());
        assert_eq!(port.sample_rate(), Some(48000.0));
        let bare = LoopbackPort::new(&Patch::default(), false);
        assert!(bare.telemetry().is_none() && bare.meter().is_none() && bare.sample_rate().is_none());
    }
}
