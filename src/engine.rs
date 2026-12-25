use crate::asio::*;
use std::{
    cell::UnsafeCell,
    ptr::null_mut,
    sync::{
        atomic::{
            AtomicI32, AtomicU32, AtomicU64, AtomicU8,
            Ordering::{AcqRel, Acquire, Relaxed, SeqCst},
        },
        Arc,
    },
};
use windows::Win32::System::Com::*;
use windows_sys::Win32::{
    Foundation::CloseHandle,
    System::{Performance::*, Threading::*},
};
pub type Frame = [f32; 2];
pub const DELAY: usize = 96;
pub const CAP: usize = 16384;
pub const FAIL: i32 = 0x80004005u32 as i32;
pub const PENDING: i32 = 0x8000000au32 as i32;
pub const ABORTED: i32 = 0x80004004u32 as i32;
pub const TIMEOUT: i32 = 0x800705b4u32 as i32;
pub const BUSY: i32 = 0x800700aau32 as i32;
// Worker phases. Every transition is atomic, so the worker and the thread that
// stops it always agree on whether the host may still be called.
/// The device is opening. The host has not been called yet.
pub const STARTING: u8 = 0;
/// The stream runs and may call the host until the worker is joined.
pub const ONLINE: u8 = 1;
/// The owner stopped the worker. It must not enter the host again after this
/// phase unless it was already ONLINE and the owner joins it.
pub const CANCELLED: u8 = 2;
/// The stream failed and released the device. The host has not been asked for a
/// reset yet, and a stop in this phase withdraws the request.
pub const ENDED: u8 = 3;
/// The worker is delivering the reset request, its last call to the host. The
/// host may stop, dispose and restart from inside it.
pub const RESETTING: u8 = 4;
pub struct Event(pub Ptr);
// Kernel events may be signalled and waited on by different threads.
unsafe impl Sync for Event {}
unsafe impl Send for Event {}
impl Event {
    pub fn new(manual: bool) -> Result<Self, i32> {
        let h = unsafe { CreateEventW(null_mut(), manual.into(), 0, std::ptr::null()) };
        if h.is_null() {
            Err(FAIL)
        } else {
            Ok(Self(h))
        }
    }
    pub fn signal(&self) {
        unsafe {
            SetEvent(self.0);
        }
    }
    pub fn wait(&self, ms: u32) -> bool {
        unsafe { WaitForSingleObject(self.0, ms) == 0 }
    }
}
impl Drop for Event {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}
#[derive(Default)]
pub struct Stats {
    pub exclusive: std::sync::atomic::AtomicBool,
    pub events: AtomicU32,
    pub minimum: AtomicU32,
    pub empty: AtomicU32,
    pub errors: AtomicU32,
    pub gaps: AtomicU32,
    pub discontinuities: AtomicU32,
    pub shortages: AtomicU32,
    pub overflows: AtomicU32,
    pub jumps: AtomicU32,
    pub slow: AtomicU32,
    pub goal: AtomicU32,
    pub hz: u32,
    pub bypass: bool,
    pub native_error: [AtomicU32; 3],
    sequence: AtomicU64,
    position: AtomicU64,
    pub render_period: AtomicU32,
    pub capture_period: AtomicU32,
    pub direct_in: AtomicU32,
    pub direct_out: AtomicU32,
    pub frames: AtomicU64,
    ns: AtomicU64,
    pub status: AtomicI32,
}
impl Stats {
    pub fn configured(hz: u32, bypass: bool) -> Arc<Self> {
        Arc::new(Self {
            hz,
            bypass,
            ..Self::default()
        })
    }
    pub fn rate(&self) -> u32 {
        if self.hz == 44100 {
            44100
        } else {
            48000
        }
    }
    pub fn delay(&self) -> usize {
        if self.bypass {
            0
        } else {
            (self.rate() / 500) as usize
        }
    }
    // Single writer. Retry if publication overlaps either load.
    fn publish(&self, frames: u64, ns: u64) {
        self.sequence.fetch_add(1, SeqCst);
        self.position.store(frames, SeqCst);
        self.ns.store(ns, SeqCst);
        self.sequence.fetch_add(1, SeqCst);
    }
    pub fn snapshot(&self) -> (u64, u64) {
        loop {
            let seq = self.sequence.load(SeqCst);
            let pair = (self.position.load(SeqCst), self.ns.load(SeqCst));
            if seq & 1 == 0 && seq == self.sequence.load(SeqCst) {
                return pair;
            }
        }
    }
    fn budget(&self, elapsed: i64, freq: i64, n: usize) {
        if elapsed * self.rate() as i64 > freq * n as i64 {
            self.slow.fetch_add(1, Relaxed);
        }
    }

    pub fn period(&self) -> usize {
        match self.render_period.load(Relaxed) {
            0 => (self.rate() / 100) as usize,
            v => v as usize,
        }
    }
    pub fn input_reserve(&self, n: usize) -> usize {
        match self.capture_period.load(Relaxed) {
            0 => reserve(n, self.rate()),
            v => 2 * v as usize,
        }
    }
    pub fn target(&self, n: usize) -> usize {
        if n < 512 {
            2 * self.period()
        } else {
            2 * n + self.rate() as usize / 50
        }
    }
    pub fn latency(&self, n: usize, inputs: bool) -> (i32, i32) {
        let mut a = self.direct_in.load(Relaxed) as usize;
        let mut b = self.direct_out.load(Relaxed) as usize;
        if a == 0 {
            a = n + self.input_reserve(n)
        }
        if b == 0 {
            let goal = self.goal.load(Relaxed) as usize;
            b = (if goal == 0 { self.target(n) } else { goal }) + self.delay() + n / 2
        }
        (if inputs { a as i32 } else { 0 }, b as i32)
    }
    /// Record why startup failed. The first reason wins.
    pub fn fail(&self, code: i32) {
        if self
            .status
            .compare_exchange(PENDING, code, AcqRel, Relaxed)
            .is_ok()
        {
            self.errors.fetch_add(1, Relaxed);
        }
    }
    pub fn gap(&self, kind: &AtomicU32) {
        kind.fetch_add(1, Relaxed);
        self.gaps.fetch_add(1, Relaxed);
    }
}
pub fn reserve(n: usize, hz: u32) -> usize {
    hz as usize / 50 + if n >= 512 { n } else { 0 }
}
#[derive(Clone, Copy)]
pub struct Routes {
    pub native: bool,
    pub exclusive: bool,
    pub shared: bool,
}
impl Routes {
    pub fn select(forced: u32, inputs: bool, n: usize) -> Self {
        let mode = if cfg!(test) { 0 } else { crate::panel::mode() };
        Self {
            native: if forced == 0 {
                mode == 0
            } else {
                forced == 1 && crate::panel::card().is_empty()
            },
            exclusive: (forced == 3 || (forced == 0 && mode == 2)) && inputs && n <= 256,
            shared: forced == 0 || forced == 2,
        }
    }
}
pub struct Buffers {
    pub test_backend: u32,
    pub n: usize,
    pub used: [bool; 4],
    pub cb: Callbacks,
    samples: Box<[UnsafeCell<f32>]>,
}
// Stable planar storage. The host may access a half only during bufferSwitch.
// Exactly one worker owns both halves outside that callback.
unsafe impl Sync for Buffers {}
impl Buffers {
    pub fn new(n: usize, cb: Callbacks) -> Self {
        Self {
            n,
            used: [false; 4],
            test_backend: 0,
            cb,
            samples: (0..8 * n).map(|_| UnsafeCell::new(0.)).collect(),
        }
    }
    pub fn plane(&self, ch: usize, half: usize) -> *mut f32 {
        debug_assert!(ch < 4 && half < 2);
        self.samples
            .as_ptr()
            .wrapping_add((ch * 2 + half) * self.n)
            .cast_mut()
            .cast()
    }
    pub fn recording(&self) -> bool {
        self.used[2] || self.used[3]
    }
}
struct Limiter {
    ring: [Frame; DELAY + 1],
    caps: [f32; DELAY + 1],
    pos: usize,
    gain: f32,
    delay: usize,
    release: f32,
}
impl Limiter {
    fn new(delay: usize, hz: u32) -> Self {
        Self {
            delay,
            release: 0.00026 * 48000. / hz as f32,
            ring: [[0.; 2]; DELAY + 1],
            caps: [1.; DELAY + 1],
            pos: 0,
            gain: 1.,
        }
    }
    fn process(&mut self, x: Frame) -> Frame {
        const MAX: f32 = 0.89125094;
        let x = x.map(|v| if v.is_finite() { v } else { 0. });
        if self.delay == 0 {
            return x.map(|v| v.clamp(-1., 1.));
        }
        let peak = x[0].abs().max(x[1].abs());
        self.ring[self.pos] = x;
        self.caps[self.pos] = if peak > MAX { MAX / peak } else { 1. };
        self.pos = (self.pos + 1) % (self.delay + 1);
        let mut gain = self.gain + (1. - self.gain) * self.release;
        for j in 0..=self.delay {
            let cap = self.caps[(self.pos + j) % (self.delay + 1)];
            gain = gain.min(cap + (1. - cap) * (j as f32 / self.delay as f32));
        }
        self.gain = gain;
        self.ring[self.pos].map(|v| (v * gain).clamp(-MAX, MAX))
    }
}
pub struct Engine {
    pub buffers: Arc<Buffers>,
    pub stats: Arc<Stats>,
    pub quit: Arc<Event>,
    pub ready: Arc<Event>,
    pub phase: Arc<AtomicU8>,
    pub block: Vec<Frame>,
    limiter: Limiter,
    half: usize,
    pub clock_origin: Option<u64>,
    freq: i64,
    pub started: bool,
}
fn ticks() -> i64 {
    let mut t = 0;
    unsafe {
        QueryPerformanceCounter(&mut t);
    }
    t
}
impl Engine {
    pub fn new(
        buffers: Arc<Buffers>,
        stats: Arc<Stats>,
        quit: Arc<Event>,
        ready: Arc<Event>,
    ) -> Self {
        let mut freq = 0;
        unsafe {
            QueryPerformanceFrequency(&mut freq);
        }
        let limiter = Limiter::new(stats.delay(), stats.rate());
        let block = vec![[0.; 2]; buffers.n];
        Self {
            buffers,
            stats,
            quit,
            ready,
            phase: Arc::default(),
            block,
            limiter,
            clock_origin: None,
            half: 0,
            freq,
            started: false,
        }
    }
    fn advance(&self, from: u8, to: u8) -> bool {
        self.phase
            .compare_exchange(from, to, AcqRel, Acquire)
            .is_ok()
    }
    /// Enter the running phase. False means that the host already gave up on
    /// this start: release the device without calling the host.
    #[must_use]
    pub fn online(&mut self) -> bool {
        if !self.advance(STARTING, ONLINE) {
            return false;
        }
        #[cfg(test)]
        crate::mock::pause(crate::mock::Point::Online);
        self.started = true;
        self.stats.status.store(0, Relaxed);
        self.ready.signal();
        true
    }
    pub fn mix(&mut self, mut input: impl FnMut() -> Frame) {
        let t = ticks();
        let b = &self.buffers;
        let frames = self.stats.frames.load(Relaxed);
        let ns = match self.clock_origin {
            Some(origin) => {
                origin + (frames as u128 * 1_000_000_000 / self.stats.rate() as u128) as u64
            }
            None => (t as i128 * 1_000_000_000 / self.freq as i128) as u64,
        };
        self.stats.publish(frames, ns);
        let [l, r, a, c] = std::array::from_fn(|i| b.plane(i, self.half));
        unsafe {
            l.write_bytes(0, b.n);
            r.write_bytes(0, b.n);
            if b.recording() {
                for j in 0..b.n {
                    let x = input();
                    a.add(j).write(x[0]);
                    c.add(j).write(x[1]);
                }
            }
            if let Some(swap) = b.cb.swap {
                swap(self.half as i32, 1);
            }
            for (j, out) in self.block.iter_mut().enumerate() {
                *out = self.limiter.process([*l.add(j), *r.add(j)]);
            }
        }
        self.stats.budget(ticks() - t, self.freq, b.n);
        self.stats.frames.fetch_add(b.n as u64, Relaxed);
        self.half ^= 1;
    }
    pub fn run(mut self) {
        let mut idx = 0;
        unsafe {
            let task = AvSetMmThreadCharacteristicsW(windows_sys::w!("Pro Audio"), &mut idx);
            let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let result = if hr.is_err() {
                Err(hr.0)
            } else {
                let routes = Routes::select(
                    self.buffers.test_backend,
                    self.buffers.recording(),
                    self.buffers.n,
                );
                let mut result = if routes.native {
                    crate::native::run(&mut self)
                } else {
                    Err(FAIL)
                };
                if !cfg!(test) && result.is_err() && !self.started && !self.quit.wait(0) {
                    if routes.exclusive {
                        result = crate::wasapi::exclusive(&mut self).map_err(|e| e.code().0);
                    }
                    if routes.shared && result.is_err() && !self.started && !self.quit.wait(0) {
                        result = crate::wasapi::run(&mut self).map_err(|e| e.code().0);
                    }
                }
                CoUninitialize();
                result
            };
            let failed = result.is_err();
            if let Err(code) = result {
                if self.started {
                    self.stats.errors.fetch_add(1, Relaxed);
                    self.stats.status.store(code, Relaxed);
                } else {
                    self.stats.fail(code);
                }
                self.ready.signal();
            }
            if !task.is_null() {
                AvRevertMmThreadCharacteristics(task);
            }
            // Last step: the device is closed and this thread has no more work.
            // A stop that wins either race makes the request unnecessary.
            if failed && self.advance(ONLINE, ENDED) {
                #[cfg(test)]
                crate::mock::pause(crate::mock::Point::Ended);
                if let Some(msg) = self.buffers.cb.msg {
                    crate::reset::request(&self.phase, msg);
                }
            }
        }
    }
}
#[test]
fn stereo_limiter() {
    let mut lim = Limiter::new(96, 48000);
    for i in 0..96000 {
        let x = if i == 0 {
            4.
        } else {
            (i as f32 * 0.07).sin() * 2.
        };
        let [l, r] = lim.process([x, x / 2.]);
        if i < 96 {
            assert_eq!(l, 0.)
        }
        if i == 96 {
            assert!(l > 0.89)
        }
        assert!(l.abs() <= 0.89126 && (l - 2. * r).abs() < 1e-6);
    }
    for _ in 0..100 {
        assert!(lim.process([f32::NAN, f32::INFINITY])[0].is_finite());
    }
}

#[test]
fn profiles_and_budget() {
    for (rate, delay) in [(44100, 88), (48000, 96)] {
        let normal = Stats::configured(rate, false);
        let bypass = Stats::configured(rate, true);
        assert_eq!(
            normal.latency(128, true).1 - bypass.latency(128, true).1,
            delay
        );
        let mut lim = Limiter::new(0, rate);
        assert_eq!(lim.process([1., 0.95]), [1., 0.95]);
        assert_eq!(lim.process([f32::NAN, -2.]), [0., -1.]);
        let mut lim = Limiter::new(delay as usize, rate);
        for i in 0..=delay {
            assert_eq!(
                lim.process([if i == 0 { 0.5 } else { 0. }; 2]),
                [if i == delay { 0.5 } else { 0. }; 2]
            );
        }
        normal.budget(95 + 10, rate as i64, 100);
        normal.budget(100, rate as i64, 100);
        assert_eq!(normal.slow.load(Relaxed), 1);
    }
}
