//! The USB callback only copies packets. The worker calls the host on whole blocks.
use crate::{asio::*, engine::*};
use std::{
    ptr::null_mut,
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::*},
        Arc, Mutex, RwLock,
    },
};
#[cfg(not(test))]
use windows::core::GUID;
use windows::core::{IUnknown, Interface};
use windows_sys::Win32::System::Threading::WaitForMultipleObjects;

#[cfg(not(test))]
const BEHRINGER: GUID = GUID::from_u128(0x581abe50_4577_45c8_b41f_f202c45d32ae);
#[cfg(not(test))]
#[link(name = "ole32")]
extern "system" {
    fn CoCreateInstance(
        id: *const GUID,
        outer: Ptr,
        ctx: u32,
        iid: *const GUID,
        out: *mut Ptr,
    ) -> i32;
}

// Single producer and consumer per ring. Publish the entire packet/block
// with one release store. Wrapping counters work across long sessions.
struct Ring {
    data: Box<[AtomicU64]>,
    write: AtomicUsize,
    read: AtomicUsize,
}
impl Ring {
    fn new(silence: usize) -> Self {
        Self {
            data: (0..CAP).map(|_| AtomicU64::new(0)).collect(),
            write: AtomicUsize::new(silence),
            read: AtomicUsize::new(0),
        }
    }
    fn len(&self) -> usize {
        self.write
            .load(Acquire)
            .wrapping_sub(self.read.load(Acquire))
    }
    fn available(&self) -> usize {
        (self.len() as isize).max(0) as usize
    }
    fn put(&self, i: usize, x: Frame) {
        self.data[i % CAP].store(
            x[0].to_bits() as u64 | (x[1].to_bits() as u64) << 32,
            Relaxed,
        );
    }
    fn get(&self, i: usize) -> Frame {
        let x = self.data[i % CAP].load(Relaxed);
        [f32::from_bits(x as u32), f32::from_bits((x >> 32) as u32)]
    }
}
fn lead(n: usize, p: usize) -> usize {
    n + p + if n >= 512 { 2 * n } else { n.max(192) }
}
struct Bridge {
    io: [[*mut i32; 2]; 4],
    packet: usize,
    wake: Event,
    stats: Arc<Stats>,
    input: Ring,
    output: Ring,
    reset: AtomicBool,
    streaming: AtomicBool,
}
// The device owns these pointers from createBuffers until disposeBuffers.
// Only its serial bufferSwitch callback touches them, under OWNER's read guard.
unsafe impl Send for Bridge {}
unsafe impl Sync for Bridge {}
impl Bridge {
    fn new(e: &Engine, packet: usize, b: &[Buffer; 4]) -> Result<Self, i32> {
        Ok(Self {
            io: b.map(|v| v.data.map(|p| p.cast())),
            packet,
            wake: Event::new(false)?,
            stats: e.stats.clone(),
            input: Ring::new(0),
            output: Ring::new(lead(e.buffers.n, packet)),
            reset: false.into(),
            streaming: false.into(),
        })
    }
    unsafe fn transfer(&self, i: usize) {
        let n = self.packet;
        if !self.streaming.load(Acquire) {
            for ch in &self.io[..2] {
                ch[i].write_bytes(0, n);
            }
            self.wake.signal();
            return;
        }
        let w = self.input.write.load(Relaxed);
        let r = self.output.read.load(Relaxed);
        // Silence consumes time too. A negative distance is audio the
        // producer still owes, which must never be played late.
        let take = self.output.available().min(n);
        let space = self.input.len() <= CAP - n;
        if take < n {
            self.stats.empty.fetch_add(1, Relaxed);
        }
        for j in 0..n {
            if space && !self.io[2][i].is_null() {
                self.input.put(
                    w.wrapping_add(j),
                    [2, 3].map(|k| *self.io[k][i].add(j) as f32 / 2147483648.),
                );
            }
            let x = if j < take {
                self.output.get(r.wrapping_add(j))
            } else {
                [0.; 2]
            };
            for (ch, sample) in x.into_iter().enumerate() {
                self.io[ch][i].add(j).write((sample * 2147483648.) as i32);
            }
        }
        self.output.read.store(r.wrapping_add(n), Release);
        if space {
            self.input.write.store(w.wrapping_add(n), Release)
        } else {
            self.stats.gap(&self.stats.overflows);
        }
        self.stats.events.fetch_add(1, Relaxed);
        self.wake.signal();
    }
    fn mix(&self, e: &mut Engine) -> Result<(), i32> {
        self.mix_with(e, || {})
    }
    fn mix_with(&self, e: &mut Engine, before_publish: impl FnOnce()) -> Result<(), i32> {
        let n = e.buffers.n;
        if self.output.available() > CAP - n {
            return Err(FAIL);
        }
        let mut r = self.input.read.load(Relaxed);
        let end = r.wrapping_add(n);
        // Read each input frame before advancing the consumer cursor. No input
        // planes means the same ring acts solely as a USB sample clock.
        e.mix(|| {
            let x = self.input.get(r);
            r = r.wrapping_add(1);
            x
        });
        self.input.read.store(end, Release);
        before_publish();
        let w = self.output.write.load(Relaxed);
        for (j, &x) in e.block.iter().enumerate() {
            self.output.put(w.wrapping_add(j), x);
        }
        self.stats
            .minimum
            .fetch_min(self.output.available() as u32, Relaxed);
        self.output.write.store(w.wrapping_add(n), Release);
        Ok(())
    }
}
static SESSION: Mutex<()> = Mutex::new(());
static OWNER: RwLock<Option<Bridge>> = RwLock::new(None);
unsafe extern "system" fn swap(i: i32, _: i32) {
    if (0..2).contains(&i) {
        if let Ok(owner) = OWNER.try_read() {
            if let Some(b) = owner.as_ref() {
                b.transfer(i as usize);
            }
        }
    }
}
unsafe extern "system" fn rate(_: f64) {
    message(3, 0, null_mut(), null_mut());
}
unsafe extern "system" fn message(code: i32, value: i32, _: Ptr, _: *mut f64) -> i32 {
    match code {
        1 => matches!(value, 2 | 3 | 5).into(),
        2 => 2,
        3 | 5 => {
            if let Ok(owner) = OWNER.try_read() {
                if let Some(b) = owner.as_ref() {
                    b.reset.store(true, Release);
                    b.wake.signal();
                }
            }
            1
        }
        _ => 0,
    }
}
struct Session<'a> {
    device: &'a IUnknown,
    api: &'a Asio,
    running: bool,
}
impl Drop for Session<'_> {
    fn drop(&mut self) {
        unsafe {
            let p = self.device.as_raw();
            if self.running {
                (self.api.stop)(p);
            }
            *OWNER.write().unwrap() = None;
            (self.api.dispose)(p);
        }
    }
}
#[cfg(not(test))]
unsafe fn open() -> Result<IUnknown, i32> {
    let mut p = null_mut();
    let hr = CoCreateInstance(&BEHRINGER, null_mut(), 1, &BEHRINGER, &mut p);
    if hr < 0 {
        return Err(hr);
    }
    if p.is_null() {
        return Err(FAIL);
    }
    Ok(IUnknown::from_raw(p))
}
#[cfg(test)]
use crate::mock::open;
pub unsafe fn supports(hz: u32) -> bool {
    let Ok(_lock) = SESSION.try_lock() else {
        return false;
    };
    let Ok(device) = open() else { return false };
    let p = device.as_raw();
    let api = &**p.cast::<*const Asio>();
    let mut current = 0.;
    (api.init)(p, null_mut()) != 0
        && (api.rate)(p, &mut current) == 0
        && (current == hz as f64 || (api.can_rate)(p, hz as f64) == 0)
}
pub unsafe fn run(e: &mut Engine) -> Result<(), i32> {
    let stats = e.stats.clone();
    let fail = |stage: u32, code: i32, value: i32| {
        let [at, reason, actual] = &stats.native_error;
        reason.store(code as u32, Relaxed);
        actual.store(value as u32, Relaxed);
        at.store(stage, Release);
        if code == 0 {
            FAIL
        } else {
            code
        }
    };
    let _exclusive = SESSION.try_lock().map_err(|_| fail(1, BUSY, 0))?;
    let device = open().map_err(|hr| fail(2, hr, 0))?;
    let p = device.as_raw();
    let api = &**p.cast::<*const Asio>();
    let (mut hz, mut a, mut b, mut size, mut step) = (0., 0, 0, 0, 0);
    let n = e.buffers.n;
    if (api.init)(p, null_mut()) == 0 {
        return Err(fail(3, FAIL, 0));
    }
    let wanted = stats.rate() as f64;
    let mut rc = (api.rate)(p, &mut hz);
    if rc == 0 && hz != wanted {
        rc = (api.can_rate)(p, wanted);
        if rc == 0 {
            rc = (api.set_rate)(p, wanted)
        }
        if rc == 0 {
            rc = (api.rate)(p, &mut hz)
        }
    }
    if rc != 0 || hz != wanted {
        return Err(fail(4, rc, hz as i32));
    }
    let rc = (api.sizes)(p, &mut a, &mut b, &mut size, &mut step);
    if rc != 0 || size <= 0 || size as usize > n.max(256) {
        return Err(fail(5, rc, size));
    }
    let packet = size as usize;
    let mut hw = stereo();
    let count = if e.buffers.recording() { 4 } else { 2 };
    for buf in &hw[..count] {
        let mut info = Channel {
            ch: buf.ch,
            input: buf.input,
            ..Default::default()
        };
        let rc = (api.channel)(p, &mut info);
        if rc != 0 || info.kind != 18 {
            return Err(fail(6, rc, info.kind));
        }
    }
    let cb = Callbacks {
        swap: Some(swap),
        rate: Some(rate),
        msg: Some(message),
        time: None,
    };
    // Opening may outlive the host's patience. Do not start a cancelled stream.
    if e.quit.wait(0) {
        return Err(ABORTED);
    }
    let rc = (api.create)(p, hw.as_mut_ptr(), count as i32, size, &cb);
    if rc != 0 {
        return Err(fail(7, rc, size));
    }
    let mut session = Session {
        device: &device,
        api,
        running: false,
    };
    if hw[..count]
        .iter()
        .any(|b| b.data.into_iter().any(|p| p.is_null()))
    {
        return Err(fail(7, FAIL, size));
    }
    let rc = (api.latency)(p, &mut a, &mut b);
    if rc != 0 || a < 0 || b < 0 {
        return Err(fail(8, rc, a.min(b)));
    }
    *OWNER.write().unwrap() = Some(Bridge::new(e, packet, &hw).map_err(|hr| fail(11, hr, 0))?);
    let guard = OWNER.read().unwrap();
    let bridge = guard.as_ref().unwrap();
    if e.quit.wait(0) {
        return Err(ABORTED);
    }
    let rc = (api.start)(p);
    if rc != 0 {
        return Err(fail(9, rc, 0));
    }
    session.running = true;
    let waits = [e.quit.0, bridge.wake.0];
    if WaitForMultipleObjects(2, waits.as_ptr(), 0, 1500) != 1
        || e.quit.wait(250)
        || bridge.reset.load(Acquire)
    {
        return Err(fail(10, FAIL, bridge.reset.load(Acquire) as i32));
    }
    e.stats.direct_in.store(a as u32 + n as u32, Relaxed);
    e.stats.direct_out.store(
        b as u32 + (lead(n, packet) - n + e.stats.delay()) as u32,
        Relaxed,
    );
    bridge.streaming.store(true, Release);
    if !e.online() {
        return Ok(());
    }
    let result = 'stream: loop {
        match WaitForMultipleObjects(2, waits.as_ptr(), 0, 2000) {
            0 => break Ok(()),
            1 if !bridge.reset.load(Acquire) => {
                while bridge.input.len() >= n {
                    if e.quit.wait(0) {
                        break 'stream Ok(());
                    }
                    if let Err(hr) = bridge.mix(e) {
                        break 'stream Err(hr);
                    }
                    #[cfg(test)]
                    crate::mock::pause(crate::mock::Point::BetweenBlocks);
                }
            }
            _ => break Err(FAIL),
        }
    };
    bridge.streaming.store(false, Release);
    result
}

#[path = "queue.rs"]
mod queue;
pub use queue::check_queues;
