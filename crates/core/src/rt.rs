//! Lock-free transport between the audio thread and everything else
//! (TDD section 6, ADR 0005).
//!
//! The audio-thread side of every type here uses atomics only: nothing can
//! block, allocate, or be left torn by a thread that stops at an arbitrary
//! point.
//!
//! * [`SharedParams`]: the current patch, readable from any thread.
//! * [`EditQueue`]: bounded lock-free queue of editor edits (one producer,
//!   one consumer).
//! * [`EditBacklog`]: the bounded, non-real-time buffer in front of it,
//!   with an explicit rule for what happens when it is full.
//! * [`RestoreMailbox`]: whole validated patches (state restores) for the
//!   audio thread, each delivered complete or not at all.
//! * [`SharedMeter`]: real measurements for the editor.
//! * [`TelemetryRing`]: spectral frames for the editor, bounded and lossy.
//!
//! The parameter, edit, restore and meter transport is adapted from
//! Attractor's `crates/core/src/rt.rs` (same owner and licence; ADR 0001
//! records the commit). The telemetry ring is Mutation's own.

use crate::engine::Meter;
use crate::params::{ParamId, Patch, PARAM_COUNT};
use crate::spectral::telemetry::{TelemetryFrame, DISPLAY_BINS};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

/// Current plain parameter values, readable from any thread: what the host
/// is told when it asks for a value and what a saved state holds.
#[derive(Debug)]
pub struct SharedParams {
    values: [AtomicU64; PARAM_COUNT],
}

impl Default for SharedParams {
    fn default() -> Self {
        Self::new(&Patch::default())
    }
}

impl SharedParams {
    pub fn new(patch: &Patch) -> Self {
        SharedParams { values: std::array::from_fn(|i| AtomicU64::new(patch.0[i].to_bits())) }
    }

    /// Plain value.
    #[inline]
    pub fn get(&self, id: ParamId) -> f64 {
        f64::from_bits(self.values[id.index()].load(Ordering::Relaxed))
    }

    /// Normalized value.
    #[inline]
    pub fn normalized(&self, id: ParamId) -> f64 {
        id.desc().to_normalized(self.get(id))
    }

    /// Stores a canonical plain value.
    #[inline]
    pub fn set(&self, id: ParamId, plain: f64) {
        self.values[id.index()].store(plain.to_bits(), Ordering::Relaxed);
    }

    /// Writes `new` only if the value is still `expected`; `false` if
    /// another writer changed it in between. An edit that has to take itself
    /// back uses this, so that it never overwrites a value written after it.
    #[inline]
    pub fn replace_if(&self, id: ParamId, expected: f64, new: f64) -> bool {
        self.values[id.index()].compare_exchange(expected.to_bits(), new.to_bits(), Ordering::Relaxed, Ordering::Relaxed).is_ok()
    }

    /// Replaces every value (state restore). Not atomic as a set: callers
    /// that need a coherent set to cross threads use [`RestoreMailbox`].
    pub fn set_all(&self, patch: &Patch) {
        for (slot, v) in self.values.iter().zip(patch.0.iter()) {
            slot.store(v.to_bits(), Ordering::Relaxed);
        }
    }

    pub fn snapshot(&self) -> Patch {
        Patch(std::array::from_fn(|i| f64::from_bits(self.values[i].load(Ordering::Relaxed))))
    }
}

/// Kind of an editor-to-audio message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum EditKind {
    Value = 0,
    Begin = 1,
    End = 2,
}

/// One editor-to-audio message.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EditEvent {
    pub kind: EditKind,
    pub id: ParamId,
    /// Plain value (meaningful for [`EditKind::Value`]); carried bit for bit.
    pub value: f64,
    /// Restore generation the edit was made in (see [`edit_epoch`]): an
    /// edit made before a later state restore must not be applied on top of
    /// the restored state.
    pub epoch: u16,
}

/// Number of distinct restore generations an event can carry.
///
/// Attractor uses 64 here. Mutation uses 65 536: with 64, a host that loads
/// more than 31 states between two audio blocks while an editor edit is
/// queued (stepping through presets while the transport is stopped) could
/// make that edit look "ahead" for ever and block the queue behind it.
pub const EDIT_EPOCHS: u32 = 1 << 16;

/// The generation tag for restore number `restores` (wraps; an edit would
/// have to wait in the queue across 32 768 restores to be misjudged).
#[inline]
pub fn edit_epoch(restores: u32) -> u16 {
    (restores % EDIT_EPOCHS) as u16
}

/// Where an edit made in generation `event` stands relative to the
/// generation `current` of the patch it would be applied to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditAge {
    /// Made on the patch that is current.
    Current,
    /// Made before a restore that has since replaced the patch: superseded.
    Stale,
    /// Made after a restore the consumer has not taken yet: it must wait.
    Ahead,
}

/// Classifies an edit's generation (both wrap at [`EDIT_EPOCHS`]).
#[inline]
pub fn edit_age(event: u16, current: u16) -> EditAge {
    match (event as u32 + EDIT_EPOCHS - current as u32) % EDIT_EPOCHS {
        0 => EditAge::Current,
        d if d < EDIT_EPOCHS / 2 => EditAge::Ahead,
        _ => EditAge::Stale,
    }
}

impl EditEvent {
    /// Header word: 16 bits generation, 8 bits kind, 32 bits parameter ID,
    /// and a non-zero marker so an empty slot never decodes.
    fn header(&self) -> u64 {
        (1u64 << 63) | ((self.epoch as u64 % EDIT_EPOCHS as u64) << 40) | ((self.kind as u64) << 32) | self.id.id() as u64
    }

    fn from_words(header: u64, value: u64) -> Option<EditEvent> {
        if header >> 63 != 1 {
            return None;
        }
        let kind = match (header >> 32) & 0xff {
            0 => EditKind::Value,
            1 => EditKind::Begin,
            2 => EditKind::End,
            _ => return None,
        };
        let id = ParamId::from_id((header & 0xffff_ffff) as u32)?;
        Some(EditEvent { kind, id, value: f64::from_bits(value), epoch: ((header >> 40) & 0xffff) as u16 })
    }
}

/// Bounded single-producer single-consumer queue of [`EditEvent`]s.
///
/// `push` fails when full: the producer keeps the event and retries, so an
/// overload is never a silent loss. With more than one producer or consumer
/// the queue stays memory-safe but may drop or repeat events; callers that
/// have several producer threads serialize them with a lock on the
/// non-real-time side.
#[derive(Debug)]
pub struct EditQueue {
    headers: Box<[AtomicU64]>,
    values: Box<[AtomicU64]>,
    mask: usize,
    head: AtomicUsize,
    tail: AtomicUsize,
}

impl EditQueue {
    /// `capacity` is rounded up to a power of two.
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.max(2).next_power_of_two();
        EditQueue {
            headers: (0..cap).map(|_| AtomicU64::new(0)).collect(),
            values: (0..cap).map(|_| AtomicU64::new(0)).collect(),
            mask: cap - 1,
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
        }
    }

    pub fn capacity(&self) -> usize {
        self.mask + 1
    }

    /// Producer side. Returns `false` if the queue is full.
    pub fn push(&self, event: EditEvent) -> bool {
        let tail = self.tail.load(Ordering::Relaxed);
        let head = self.head.load(Ordering::Acquire);
        if tail.wrapping_sub(head) > self.mask {
            return false;
        }
        self.headers[tail & self.mask].store(event.header(), Ordering::Relaxed);
        self.values[tail & self.mask].store(event.value.to_bits(), Ordering::Relaxed);
        self.tail.store(tail.wrapping_add(1), Ordering::Release);
        true
    }

    /// Consumer side: the next event without removing it. Wait-free.
    pub fn peek(&self) -> Option<EditEvent> {
        let head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        if head == tail {
            return None;
        }
        EditEvent::from_words(self.headers[head & self.mask].load(Ordering::Relaxed), self.values[head & self.mask].load(Ordering::Relaxed))
    }

    /// Consumer side. Wait-free.
    pub fn pop(&self) -> Option<EditEvent> {
        let head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        if head == tail {
            return None;
        }
        let header = self.headers[head & self.mask].load(Ordering::Relaxed);
        let value = self.values[head & self.mask].load(Ordering::Relaxed);
        self.head.store(head.wrapping_add(1), Ordering::Release);
        EditEvent::from_words(header, value)
    }

    pub fn is_empty(&self) -> bool {
        self.head.load(Ordering::Acquire) == self.tail.load(Ordering::Acquire)
    }
}

/// What [`EditBacklog::push`] did with an edit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pushed {
    /// Queued in order.
    Accepted,
    /// The buffer was full; the value replaced the newest queued value of
    /// the same parameter (which nothing had consumed yet).
    Coalesced,
    /// The buffer was full and nothing could be replaced. The edit is not
    /// delivered and the rejection is counted for the editor to show.
    Rejected,
}

/// Bounded, ordered, non-real-time buffer of editor edits.
///
/// Full behaviour, by kind:
///
/// * `Begin` is accepted only while there is room for it **and** for its
///   `End`; otherwise the gesture is rejected as a whole (the editor does
///   not start the drag).
/// * `End` of an accepted `Begin` always fits: its slot was reserved.
/// * `Value` is replaceable: when there is no room it overwrites the newest
///   queued `Value` of the same parameter and generation, provided no
///   `Begin`/`End` of that parameter was queued after it. Otherwise it is
///   rejected.
///
/// So gesture pairs are never broken and nothing grows without bound.
#[derive(Debug)]
pub struct EditBacklog {
    pending: VecDeque<EditEvent>,
    capacity: usize,
    /// Gestures whose `Begin` was accepted and whose `End` has not been pushed.
    open: [bool; PARAM_COUNT],
    rejected: u64,
}

impl EditBacklog {
    pub fn new(capacity: usize) -> EditBacklog {
        let capacity = capacity.max(4);
        EditBacklog { pending: VecDeque::with_capacity(capacity), capacity, open: [false; PARAM_COUNT], rejected: 0 }
    }

    fn reserved(&self) -> usize {
        self.open.iter().filter(|o| **o).count()
    }

    fn reject(&mut self) -> Pushed {
        self.rejected += 1;
        Pushed::Rejected
    }

    pub fn push(&mut self, event: EditEvent) -> Pushed {
        let used = self.pending.len() + self.reserved();
        let i = event.id.index();
        match event.kind {
            EditKind::Begin => {
                if self.open[i] || used + 2 > self.capacity {
                    return self.reject();
                }
                self.open[i] = true;
                self.pending.push_back(event);
                Pushed::Accepted
            }
            EditKind::End => {
                if !self.open[i] {
                    // Its Begin was rejected: the pair stays whole by dropping both.
                    return self.reject();
                }
                self.open[i] = false;
                self.pending.push_back(event);
                Pushed::Accepted
            }
            EditKind::Value => {
                if used < self.capacity {
                    self.pending.push_back(event);
                    return Pushed::Accepted;
                }
                match self.pending.iter_mut().rev().find(|e| e.id == event.id) {
                    Some(last) if last.kind == EditKind::Value && last.epoch == event.epoch => {
                        last.value = event.value;
                        Pushed::Coalesced
                    }
                    _ => self.reject(),
                }
            }
        }
    }

    /// Moves queued edits into `queue`, oldest first, while it has room.
    pub fn pump(&mut self, queue: &EditQueue) {
        while let Some(first) = self.pending.front().copied() {
            if queue.push(first) {
                self.pending.pop_front();
            } else {
                break;
            }
        }
    }

    /// Removes and returns the oldest queued edit.
    pub fn pop(&mut self) -> Option<EditEvent> {
        self.pending.pop_front()
    }

    pub fn len(&self) -> usize {
        self.pending.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Edits rejected so far because the buffer was full.
    pub fn rejected(&self) -> u64 {
        self.rejected
    }

    /// `true` if the gesture of `id` was begun and not yet ended here.
    pub fn is_open(&self, id: ParamId) -> bool {
        self.open[id.index()]
    }
}

/// Mailbox for a complete patch (state restore) delivered to the audio
/// thread. A sequence lock makes the set atomic: the reader either gets one
/// complete post or nothing (and tries again next block). Wait-free on the
/// reader side; no retry loop.
#[derive(Debug)]
pub struct RestoreMailbox {
    seq: AtomicU32,
    values: [AtomicU64; PARAM_COUNT],
    /// Caller-defined tag delivered with the set (the restore generation).
    tag: AtomicU32,
}

impl Default for RestoreMailbox {
    fn default() -> Self {
        RestoreMailbox { seq: AtomicU32::new(0), values: std::array::from_fn(|_| AtomicU64::new(0)), tag: AtomicU32::new(0) }
    }
}

impl RestoreMailbox {
    /// Posts a complete patch with a caller-defined tag (the restore count).
    /// Callers serialize posts (single writer).
    pub fn post(&self, patch: &Patch, tag: u32) {
        self.seq.fetch_add(1, Ordering::AcqRel); // odd: writing
        self.tag.store(tag, Ordering::Release);
        for (slot, v) in self.values.iter().zip(patch.0.iter()) {
            // Release/Acquire on every slot: a reader that sees a value of
            // this post is then guaranteed to see the sequence change too.
            slot.store(v.to_bits(), Ordering::Release);
        }
        self.seq.fetch_add(1, Ordering::AcqRel); // even: complete
    }

    /// Takes the latest complete post that `last_seen` has not consumed,
    /// with its tag. Wait-free; never returns a mixture of two posts.
    pub fn take(&self, last_seen: &mut u32) -> Option<(Patch, u32)> {
        let s1 = self.seq.load(Ordering::Acquire);
        if s1 & 1 == 1 || s1 == *last_seen {
            return None;
        }
        let tag = self.tag.load(Ordering::Acquire);
        let v = Patch(std::array::from_fn(|i| f64::from_bits(self.values[i].load(Ordering::Acquire))));
        if self.seq.load(Ordering::Acquire) != s1 {
            return None;
        }
        *last_seen = s1;
        Some((v, tag))
    }

    /// Marks everything posted so far as seen (activation: the patch was
    /// already read from [`SharedParams`]).
    pub fn skip(&self, last_seen: &mut u32) {
        let s = self.seq.load(Ordering::Acquire);
        if s & 1 == 0 {
            *last_seen = s;
        }
    }
}

/// Deactivation: a restore that was posted but never taken by an audio
/// block is written to `params` again, and marked as taken. Returns whether
/// there was one.
///
/// While a block runs, the audio thread publishes the values it applies
/// (automation, editor edits). If a state is loaded during that block, those
/// writes can land after the restored patch was published, and the next
/// block, which would republish it, may never come: the host deactivates.
/// Activation builds the engine from `params` and skips the mailbox, so the
/// restore would be lost. Called on the main thread after the audio thread
/// has stopped, with mailbox writers excluded by the caller.
pub fn settle_untaken_restore(mailbox: &RestoreMailbox, params: &SharedParams, last_seen: &mut u32) -> bool {
    match mailbox.take(last_seen) {
        Some((patch, _)) => {
            params.set_all(&patch);
            true
        }
        None => false,
    }
}

/// Number of 32-bit words a [`Meter`] is published as.
const METER_WORDS: usize = 17;
/// The first words are peaks, which accumulate until the reader takes them.
const METER_PEAKS: usize = 7;

fn meter_words(m: &Meter) -> [u32; METER_WORDS] {
    [
        m.input_peak[0].to_bits(),
        m.input_peak[1].to_bits(),
        m.output_peak[0].to_bits(),
        m.output_peak[1].to_bits(),
        m.wet_pre_peak.to_bits(),
        m.wet_post_peak.to_bits(),
        m.transient.to_bits(),
        m.feedback_norm.to_bits(),
        m.protected_samples as u32,
        (m.protected_samples >> 32) as u32,
        m.invalid_samples as u32,
        (m.invalid_samples >> 32) as u32,
        m.dsp_faults,
        m.rejected_event_sets,
        m.ignored_events,
        m.tail_frames_left,
        m.quiet as u32,
    ]
}

fn meter_from(w: &[u32; METER_WORDS]) -> Meter {
    Meter {
        input_peak: [f32::from_bits(w[0]), f32::from_bits(w[1])],
        output_peak: [f32::from_bits(w[2]), f32::from_bits(w[3])],
        wet_pre_peak: f32::from_bits(w[4]),
        wet_post_peak: f32::from_bits(w[5]),
        transient: f32::from_bits(w[6]),
        feedback_norm: f32::from_bits(w[7]),
        protected_samples: w[8] as u64 | ((w[9] as u64) << 32),
        invalid_samples: w[10] as u64 | ((w[11] as u64) << 32),
        dsp_faults: w[12],
        rejected_event_sets: w[13],
        ignored_events: w[14],
        tail_frames_left: w[15],
        quiet: w[16] != 0,
    }
}

/// Real measurements published by the audio thread for the editor.
#[derive(Debug)]
pub struct SharedMeter {
    words: [AtomicU32; METER_WORDS],
    /// Incremented on every publish. A reader that sees no change knows the
    /// audio thread is not running and must not present old data as live.
    seq: AtomicU32,
    /// Sequence lock over everything but the peaks: odd while a publish is
    /// writing.
    guard: AtomicU32,
}

impl Default for SharedMeter {
    fn default() -> Self {
        let zero = meter_words(&Meter::default());
        SharedMeter { words: std::array::from_fn(|i| AtomicU32::new(zero[i])), seq: AtomicU32::new(0), guard: AtomicU32::new(0) }
    }
}

impl SharedMeter {
    /// How often [`take`](Self::take) re-reads when a publish got in the
    /// way. A publish takes some tens of nanoseconds and happens once per
    /// audio block, so even a second collision in a row is not expected,
    /// unless the audio thread lost the processor in the middle of one.
    const READ_ATTEMPTS: usize = 64;

    /// Audio thread: publishes one block's measurements. Peaks accumulate
    /// until the reader takes them; everything else is the latest value.
    /// Wait-free: plain atomic stores, no loop.
    pub fn publish(&self, m: &Meter) {
        let w = meter_words(m);
        for i in 0..METER_PEAKS {
            if f32::from_bits(w[i]) > f32::from_bits(self.words[i].load(Ordering::Relaxed)) {
                self.words[i].store(w[i], Ordering::Relaxed);
            }
        }
        // Odd while the fields below are being written (a sequence lock over
        // atomics: the reader takes only a set that belongs to one block).
        self.guard.fetch_add(1, Ordering::AcqRel);
        for i in METER_PEAKS..METER_WORDS {
            self.words[i].store(w[i], Ordering::Release);
        }
        self.guard.fetch_add(1, Ordering::AcqRel);
        self.seq.fetch_add(1, Ordering::Release);
    }

    /// Editor: reads the accumulated window, starts a new one, and returns
    /// the publish counter. Everything but the peaks comes from one block
    /// (the peaks are the largest since the last call).
    ///
    /// Never waits for the audio thread. If that thread was interrupted in
    /// the middle of a publish there is no complete set to read: the call
    /// then returns `None` (nothing to show this time) and leaves the peaks
    /// where they are for the next call.
    pub fn take(&self) -> Option<(Meter, u32)> {
        let mut reading = None;
        for _ in 0..Self::READ_ATTEMPTS {
            let before = self.guard.load(Ordering::Acquire);
            let mut w = [0u32; METER_WORDS];
            for i in METER_PEAKS..METER_WORDS {
                w[i] = self.words[i].load(Ordering::Acquire);
            }
            if before % 2 == 0 && self.guard.load(Ordering::Acquire) == before {
                reading = Some(w);
                break;
            }
            std::hint::spin_loop();
        }
        let mut w = reading?;
        for i in 0..METER_PEAKS {
            w[i] = self.words[i].swap(0f32.to_bits(), Ordering::Relaxed);
        }
        Some((meter_from(&w), self.seq.load(Ordering::Acquire)))
    }

    pub fn seq(&self) -> u32 {
        self.seq.load(Ordering::Acquire)
    }
}

/// Words per telemetry slot: frame index (2), four scalars, three band rows.
const SLOT_WORDS: usize = 2 + 4 + 3 * DISPLAY_BINS;

/// Bounded, lossy, single-producer single-consumer ring of
/// [`TelemetryFrame`]s from the audio thread to the editor.
///
/// The audio thread never waits: when the ring is full the frame is dropped
/// and counted, and the reader sees the gap in the frame indices. A slot is
/// only written while it is outside the readable range, so a frame is never
/// read half-written.
#[derive(Debug)]
pub struct TelemetryRing {
    words: Box<[AtomicU32]>,
    mask: usize,
    head: AtomicUsize,
    tail: AtomicUsize,
    dropped: AtomicU64,
    /// Set by the editor while it is open. The audio thread publishes only
    /// then, so a closed editor costs one atomic load per frame.
    enabled: AtomicU32,
}

impl TelemetryRing {
    /// Editor: turns publishing on or off.
    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on as u32, Ordering::Release);
    }

    /// `true` while an editor asked for frames.
    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire) != 0
    }

    /// `capacity` frames, rounded up to a power of two.
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.max(2).next_power_of_two();
        TelemetryRing {
            words: (0..cap * SLOT_WORDS).map(|_| AtomicU32::new(0)).collect(),
            mask: cap - 1,
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
            dropped: AtomicU64::new(0),
            enabled: AtomicU32::new(0),
        }
    }

    pub fn capacity(&self) -> usize {
        self.mask + 1
    }

    /// `true` if a push would currently succeed (the producer uses this to
    /// skip building a frame nobody can receive).
    pub fn has_room(&self) -> bool {
        let tail = self.tail.load(Ordering::Relaxed);
        let head = self.head.load(Ordering::Acquire);
        tail.wrapping_sub(head) <= self.mask
    }

    /// Audio thread: counts a frame that was not published.
    pub fn count_dropped(&self) {
        self.dropped.fetch_add(1, Ordering::Relaxed);
    }

    /// Frames dropped so far because the ring was full.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Audio thread: publishes a frame. Returns `false` (and counts a drop)
    /// if the ring is full. Wait-free.
    pub fn push(&self, frame: &TelemetryFrame) -> bool {
        let tail = self.tail.load(Ordering::Relaxed);
        let head = self.head.load(Ordering::Acquire);
        if tail.wrapping_sub(head) > self.mask {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        let base = (tail & self.mask) * SLOT_WORDS;
        let w = &self.words[base..base + SLOT_WORDS];
        w[0].store(frame.frame_index as u32, Ordering::Relaxed);
        w[1].store((frame.frame_index >> 32) as u32, Ordering::Relaxed);
        w[2].store(frame.protect.to_bits(), Ordering::Relaxed);
        w[3].store(frame.flux.to_bits(), Ordering::Relaxed);
        w[4].store(frame.feedback_norm.to_bits(), Ordering::Relaxed);
        w[5].store(frame.input_norm.to_bits(), Ordering::Relaxed);
        for b in 0..DISPLAY_BINS {
            w[6 + b].store(frame.input[b].to_bits(), Ordering::Relaxed);
            w[6 + DISPLAY_BINS + b].store(frame.output[b].to_bits(), Ordering::Relaxed);
            w[6 + 2 * DISPLAY_BINS + b].store(frame.mask[b].to_bits(), Ordering::Relaxed);
        }
        self.tail.store(tail.wrapping_add(1), Ordering::Release);
        true
    }

    /// Editor: takes the oldest unread frame.
    pub fn pop(&self) -> Option<TelemetryFrame> {
        let head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        if head == tail {
            return None;
        }
        let base = (head & self.mask) * SLOT_WORDS;
        let w = &self.words[base..base + SLOT_WORDS];
        let f = |i: usize| f32::from_bits(w[i].load(Ordering::Relaxed));
        let mut frame = TelemetryFrame {
            frame_index: w[0].load(Ordering::Relaxed) as u64 | ((w[1].load(Ordering::Relaxed) as u64) << 32),
            protect: f(2),
            flux: f(3),
            feedback_norm: f(4),
            input_norm: f(5),
            ..TelemetryFrame::default()
        };
        for b in 0..DISPLAY_BINS {
            frame.input[b] = f(6 + b);
            frame.output[b] = f(6 + DISPLAY_BINS + b);
            frame.mask[b] = f(6 + 2 * DISPLAY_BINS + b);
        }
        self.head.store(head.wrapping_add(1), Ordering::Release);
        Some(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn edit_events_carry_plain_values_bit_for_bit() {
        let q = EditQueue::new(4);
        for id in ParamId::ALL {
            for (kind, value, epoch) in [
                (EditKind::Value, id.desc().default, 0u16),
                (EditKind::Begin, id.desc().min, 65535),
                (EditKind::End, 0.1 + 0.2, 300),
                (EditKind::Value, -0.0, 5),
            ] {
                let e = EditEvent { kind, id, value, epoch };
                assert!(q.push(e));
                let back = q.pop().unwrap();
                assert_eq!((back.kind, back.id, back.epoch), (kind, id, epoch));
                assert_eq!(back.value.to_bits(), value.to_bits());
            }
        }
        assert_eq!(EditEvent::from_words(0, 0), None, "an empty slot never decodes");
        assert_eq!(EditEvent::from_words((1 << 63) | 9999, 0), None, "unknown parameter");
        assert_eq!(EditEvent::from_words((1 << 63) | (7 << 32) | 100, 0), None, "unknown kind");
        assert_eq!(edit_epoch(EDIT_EPOCHS + 3), 3);
    }

    #[test]
    fn queue_is_fifo_bounded_and_reports_full() {
        let q = EditQueue::new(8);
        assert_eq!(q.capacity(), 8);
        let ev = |i: usize| EditEvent { kind: EditKind::Value, id: ParamId::Mix, value: i as f64 / 100.0, epoch: 0 };
        for i in 0..8 {
            assert!(q.push(ev(i)));
        }
        assert!(!q.push(ev(99)), "full queue must refuse, not overwrite");
        assert_eq!(q.peek(), q.peek(), "peek does not consume");
        assert_eq!(q.peek().unwrap().value, 0.0);
        for i in 0..8 {
            assert_eq!(q.pop().unwrap().value, i as f64 / 100.0);
        }
        assert!(q.pop().is_none() && q.is_empty());
    }

    #[test]
    fn queue_survives_a_real_producer_and_consumer() {
        let q = Arc::new(EditQueue::new(64));
        let total = 200_000usize;
        let producer = {
            let q = q.clone();
            std::thread::spawn(move || {
                for i in 0..total {
                    let e = EditEvent { kind: EditKind::Value, id: ParamId::Feedback, value: (i % 1000) as f64 / 1000.0, epoch: 0 };
                    while !q.push(e) {
                        std::thread::yield_now();
                    }
                }
            })
        };
        let mut got = 0usize;
        while got < total {
            if let Some(e) = q.pop() {
                assert_eq!(e.value, (got % 1000) as f64 / 1000.0, "order broken at {got}");
                got += 1;
            } else {
                std::thread::yield_now();
            }
        }
        producer.join().unwrap();
        assert!(q.is_empty());
    }

    #[test]
    fn edit_ages_wrap() {
        assert_eq!(edit_age(5, 5), EditAge::Current);
        assert_eq!(edit_age(6, 5), EditAge::Ahead);
        assert_eq!(edit_age(4, 5), EditAge::Stale);
        assert_eq!(edit_age(0, 65535), EditAge::Ahead);
        assert_eq!(edit_age(65535, 0), EditAge::Stale);
        assert_eq!(edit_age(32767, 0), EditAge::Ahead);
        assert_eq!(edit_age(32768, 0), EditAge::Stale);
        // Hundreds of restores between two blocks do not confuse the order.
        assert_eq!(edit_age(edit_epoch(5), edit_epoch(400)), EditAge::Stale);
        assert_eq!(edit_age(edit_epoch(400), edit_epoch(5)), EditAge::Ahead);
    }

    #[test]
    fn backlog_keeps_gestures_whole_and_coalesces_values_when_full() {
        let ev = |kind, id, value| EditEvent { kind, id, value, epoch: 0 };
        let mut b = EditBacklog::new(4);
        assert_eq!(b.push(ev(EditKind::Begin, ParamId::Mix, 0.0)), Pushed::Accepted);
        assert!(b.is_open(ParamId::Mix));
        assert_eq!(b.push(ev(EditKind::Begin, ParamId::Mix, 0.0)), Pushed::Rejected, "nested begin");
        assert_eq!(b.push(ev(EditKind::Value, ParamId::Mix, 0.1)), Pushed::Accepted);
        assert_eq!(b.push(ev(EditKind::Value, ParamId::Mix, 0.2)), Pushed::Accepted);
        // Full (3 queued + 1 reserved for the End): a value coalesces...
        assert_eq!(b.push(ev(EditKind::Value, ParamId::Mix, 0.3)), Pushed::Coalesced);
        // ...a second gesture cannot start...
        assert_eq!(b.push(ev(EditKind::Begin, ParamId::Erosion, 0.0)), Pushed::Rejected);
        assert_eq!(b.push(ev(EditKind::End, ParamId::Erosion, 0.0)), Pushed::Rejected, "end of a rejected begin");
        assert_eq!(b.push(ev(EditKind::Value, ParamId::Erosion, 0.5)), Pushed::Rejected);
        // ...and the End of the open one always fits.
        assert_eq!(b.push(ev(EditKind::End, ParamId::Mix, 0.0)), Pushed::Accepted);
        assert!(!b.is_open(ParamId::Mix));
        assert_eq!((b.len(), b.rejected(), b.capacity()), (4, 4, 4));
        let q = EditQueue::new(2);
        b.pump(&q);
        assert_eq!(b.len(), 2, "the queue took what it had room for");
        assert_eq!(q.pop().unwrap().kind, EditKind::Begin);
        assert_eq!(q.pop().unwrap().value, 0.1);
        b.pump(&q);
        assert_eq!(q.pop().unwrap().value, 0.3, "the coalesced value is the latest");
        assert_eq!(q.pop().unwrap().kind, EditKind::End);
        assert!(b.is_empty() && b.pop().is_none());
    }

    #[test]
    fn mailbox_delivers_whole_patches_once() {
        let mb = Arc::new(RestoreMailbox::default());
        let mut seen = 0;
        assert!(mb.take(&mut seen).is_none());
        let a = Patch::default().with(ParamId::Feedback, 0.77);
        mb.post(&a, 0);
        assert_eq!(mb.take(&mut seen), Some((a, 0)));
        assert!(mb.take(&mut seen).is_none());
        mb.post(&a, 41);
        assert_eq!(mb.take(&mut seen), Some((a, 41)));
        // Skip marks a post as seen without delivering it.
        mb.post(&a, 42);
        mb.skip(&mut seen);
        assert!(mb.take(&mut seen).is_none());
        // An untaken restore is settled into the shared values.
        let params = SharedParams::default();
        mb.post(&a, 43);
        assert!(settle_untaken_restore(&mb, &params, &mut seen));
        assert_eq!(params.snapshot(), a);
        assert!(!settle_untaken_restore(&mb, &params, &mut seen));

        // A writer hammering alternate sets must never produce a mixed read.
        let all = |x: f64| Patch([x; PARAM_COUNT]);
        let writer = {
            let mb = mb.clone();
            std::thread::spawn(move || {
                for i in 0..50_000 {
                    mb.post(&all(if i % 2 == 0 { 0.25 } else { 0.75 }), i);
                }
            })
        };
        while !writer.is_finished() {
            if let Some((v, _)) = mb.take(&mut seen) {
                assert!(v.0.iter().all(|x| *x == v.0[0]), "torn read");
            }
        }
        writer.join().unwrap();
    }

    #[test]
    fn shared_params_hold_plain_values() {
        let p = SharedParams::default();
        p.set(ParamId::PivotHz, 440.0);
        assert_eq!(p.get(ParamId::PivotHz), 440.0);
        assert!((p.normalized(ParamId::PivotHz) - ParamId::PivotHz.desc().to_normalized(440.0)).abs() < 1e-15);
        assert!(!p.replace_if(ParamId::PivotHz, 441.0, 500.0));
        assert!(p.replace_if(ParamId::PivotHz, 440.0, 500.0));
        assert_eq!(p.get(ParamId::PivotHz), 500.0);
        p.set_all(&Patch::default());
        assert_eq!(p.snapshot(), Patch::default());
    }

    #[test]
    fn meter_accumulates_peaks_until_taken_and_round_trips_every_field() {
        let m = SharedMeter::default();
        let a = Meter { input_peak: [0.5, 0.1], wet_post_peak: 0.7, protected_samples: 3, quiet: false, ..Default::default() };
        m.publish(&a);
        let b = Meter {
            input_peak: [0.2, 0.9],
            output_peak: [0.3, 0.4],
            wet_pre_peak: 1.5,
            transient: 0.25,
            feedback_norm: 2.5,
            protected_samples: (7u64 << 32) | 5,
            invalid_samples: (9u64 << 32) | 1,
            dsp_faults: 2,
            rejected_event_sets: 3,
            ignored_events: 4,
            tail_frames_left: 123456,
            quiet: false,
            ..Default::default()
        };
        m.publish(&b);
        let (got, seq) = m.take().unwrap();
        assert_eq!(got, Meter { input_peak: [0.5, 0.9], wet_post_peak: 0.7, ..b });
        assert_eq!(seq, 2);
        let (again, seq2) = m.take().unwrap();
        assert_eq!((again.input_peak, again.wet_post_peak, seq2), ([0.0, 0.0], 0.0, 2));
        assert_eq!(again.protected_samples, (7u64 << 32) | 5, "counters are states, not windows");
        assert!(SharedMeter::default().take().unwrap().0.quiet);
    }

    #[test]
    fn telemetry_ring_is_lossy_ordered_and_shows_gaps() {
        let ring = TelemetryRing::new(4);
        assert_eq!(ring.capacity(), 4);
        assert!(!ring.is_enabled(), "off until an editor asks");
        ring.set_enabled(true);
        assert!(ring.is_enabled());
        let frame = |i: u64| {
            let mut f = TelemetryFrame {
                frame_index: i + (7u64 << 32),
                protect: 0.25,
                flux: 0.5,
                feedback_norm: 1.5,
                input_norm: 2.5,
                ..Default::default()
            };
            f.input[3] = i as f32;
            f.output[127] = 0.5 * i as f32;
            f.mask[0] = 0.125;
            f
        };
        assert!(ring.pop().is_none());
        for i in 0..4 {
            assert!(ring.has_room());
            assert!(ring.push(&frame(i)));
        }
        assert!(!ring.has_room());
        assert!(!ring.push(&frame(4)), "a full ring drops, it never blocks or overwrites");
        assert!(!ring.push(&frame(5)));
        assert_eq!(ring.dropped(), 2);
        for i in 0..4 {
            assert_eq!(ring.pop().unwrap(), frame(i));
        }
        assert!(ring.pop().is_none());
        assert!(ring.push(&frame(6)));
        // The reader sees the gap in the frame indices: 3 -> 6.
        assert_eq!(ring.pop().unwrap().frame_index, 6 + (7u64 << 32));
    }

    #[test]
    fn telemetry_ring_never_tears_under_a_real_writer() {
        let ring = Arc::new(TelemetryRing::new(8));
        let total = 50_000u64;
        let writer = {
            let ring = ring.clone();
            std::thread::spawn(move || {
                for i in 0..total {
                    let v = (i % 1000) as f32;
                    let f = TelemetryFrame {
                        frame_index: i,
                        input: [v; DISPLAY_BINS],
                        output: [v; DISPLAY_BINS],
                        mask: [v; DISPLAY_BINS],
                        ..Default::default()
                    };
                    ring.push(&f);
                }
            })
        };
        let mut last = None;
        let mut read = 0u64;
        while !writer.is_finished() || read < 1 {
            if let Some(f) = ring.pop() {
                let v = (f.frame_index % 1000) as f32;
                assert!(f.input.iter().chain(&f.output).chain(&f.mask).all(|x| *x == v), "torn frame {}", f.frame_index);
                if let Some(l) = last {
                    assert!(f.frame_index > l, "frames go forward");
                }
                last = Some(f.frame_index);
                read += 1;
            }
        }
        writer.join().unwrap();
        while ring.pop().is_some() {
            read += 1;
        }
        assert_eq!(read + ring.dropped(), total);
    }
}
