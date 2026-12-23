//! Shared by the editor's integration tests: a production engine that
//! publishes to a port the way an adapter does.
#![allow(dead_code)]

use mut_core::analysis::stimulus;
use mut_core::engine::{AudioBlock, Engine, Meter, PrepareSpec};
use mut_core::params::Patch;
use mut_core::rt::TelemetryRing;
use mut_core::spectral::telemetry::TelemetryFrame;
use mut_core::TimedEvent;
use mut_editor::LoopbackPort;
use std::sync::Arc;

/// Frames per block of the rig.
pub const BLOCK: usize = 256;

/// The production engine processing a built-in stimulus, with a telemetry
/// ring attached exactly as an adapter attaches one.
pub struct Rig {
    pub engine: Engine,
    /// The ring the engine publishes into.
    pub ring: Arc<TelemetryRing>,
    input: (Vec<f32>, Vec<f32>),
    at: usize,
    l: Vec<f32>,
    r: Vec<f32>,
    /// When set, input is replaced by exact silence.
    pub silent: bool,
    /// Published frames to withhold from the port (to make a real gap).
    pub withhold: usize,
    /// When cleared, nothing is taken out of the engine's ring (an editor
    /// that does not draw): the ring fills and the engine drops frames.
    pub relay: bool,
}

impl Rig {
    pub fn new(patch: &Patch, sample_rate: f64, source: &str) -> Rig {
        let mut engine = Engine::prepare(PrepareSpec { sample_rate, channels: 2, max_block: BLOCK }, patch).expect("prepare");
        let ring = Arc::new(TelemetryRing::new(64));
        engine.set_telemetry(Some(ring.clone()));
        let input = stimulus(source, sample_rate, 6.0, 1).expect("a built-in stimulus");
        Rig { engine, ring, input, at: 0, l: vec![0.0; BLOCK], r: vec![0.0; BLOCK], silent: false, withhold: 0, relay: true }
    }

    /// One block: the next stretch of the stimulus through the engine, its
    /// meter published to the port, and every frame the engine published
    /// handed on to the port's ring unchanged. The engine publishes only
    /// while the port's ring is enabled, as it would with the ring attached
    /// directly. Returns the frames that reached the port and the meter.
    pub fn block(&mut self, port: &LoopbackPort, events: &[TimedEvent]) -> (Vec<TelemetryFrame>, Meter) {
        let to = port.telemetry.as_ref().expect("a port with telemetry");
        self.ring.set_enabled(to.is_enabled());
        let n = self.input.0.len();
        for i in 0..BLOCK {
            let k = (self.at + i) % n;
            (self.l[i], self.r[i]) = if self.silent { (0.0, 0.0) } else { (self.input.0[k], self.input.1[k]) };
        }
        self.at = (self.at + BLOCK) % n;
        let status = self.engine.process(AudioBlock::StereoInPlace { left: &mut self.l, right: &mut self.r }, events);
        assert!(status.block_error.is_none() && !status.events_rejected);
        let mut delivered = Vec::new();
        while let Some(frame) = if self.relay { self.ring.pop() } else { None } {
            if self.withhold > 0 {
                self.withhold -= 1;
                continue;
            }
            if to.push(&frame) {
                delivered.push(frame);
            }
        }
        let meter = self.engine.take_meter();
        port.meter.as_ref().expect("a port with a meter").publish(&meter);
        (delivered, meter)
    }

    /// The samples of the last block as the host would get them.
    pub fn output(&self) -> (&[f32], &[f32]) {
        (&self.l, &self.r)
    }
}
