//! UMC22 Pulse ASIO COM server for Windows x64.
pub mod asio;
mod engine;
mod native;
pub use native::check_queues;
mod panel;
mod reset;
mod wasapi;
use asio::*;
use engine::*;
use std::{
    os::windows::io::AsRawHandle,
    ptr::null_mut,
    sync::{
        atomic::{AtomicU32, AtomicU8, Ordering::*},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
};
use windows::core::GUID;
use windows_sys::Win32::{
    Foundation::{CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_NOINTERFACE, E_POINTER},
    System::{LibraryLoader::*, Threading::WaitForSingleObject},
};

const BAD: i32 = -998;
const INVALID: i32 = -997;
const FAILED: i32 = -1000;
const UNSUPPORTED: i32 = -1000;
static OBJECTS: AtomicU32 = AtomicU32::new(0);
static FACTORY_API: Factory = Factory {
    query,
    add,
    release,
    create: instance,
    lock,
};
static API: Asio = Asio {
    query,
    add,
    release,
    init,
    name,
    version,
    error,
    start,
    stop,
    channels,
    latency,
    sizes,
    can_rate,
    rate,
    set_rate,
    clocks,
    clock,
    position,
    channel,
    create,
    dispose,
    panel: control,
    future,
    output_ready,
};

const START_MS: u32 = 5000;
const GRACE_MS: u32 = 1000;
// Workers stuck in an external driver call. They keep the device, so no
// instance may open it again until they return.
static STALLED: Mutex<Vec<JoinHandle<()>>> = Mutex::new(Vec::new());
fn device_busy() -> bool {
    let mut list = STALLED.lock().unwrap();
    list.retain(|handle| !handle.is_finished());
    !list.is_empty()
}
/// Counts a worker as a live COM object while its thread runs our code.
struct Alive;
impl Alive {
    fn new() -> Self {
        OBJECTS.fetch_add(1, SeqCst);
        Self
    }
}
impl Drop for Alive {
    fn drop(&mut self) {
        OBJECTS.fetch_sub(1, SeqCst);
    }
}
/// Keep this module mapped until the process exits. A detached thread may
/// still return into it after the host has released its last reference.
fn pin_module() {
    let mut module = null_mut();
    unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN,
            pin_module as *const u16,
            &mut module,
        );
    }
}
struct Worker {
    quit: Arc<Event>,
    ready: Arc<Event>,
    phase: Arc<AtomicU8>,
    stats: Arc<Stats>,
    handle: JoinHandle<()>,
}
impl Worker {
    fn current(&self) -> bool {
        self.handle.thread().id() == thread::current().id()
    }
    fn ended(&self) -> bool {
        matches!(self.phase.load(Acquire), ENDED | RESETTING)
    }
    /// On return the worker has exited or can make no new calls to the host.
    /// At most, the host is still inside a reset request that it has received.
    /// `grace` limits the wait for a startup or a reset request in progress.
    /// The host may handle that request by waiting for the caller of stop().
    fn stop(self, grace: u32) {
        let phase = self.phase.swap(CANCELLED, AcqRel);
        self.quit.signal();
        if phase == STARTING {
            // Also wake a start() that is still waiting on another thread.
            self.stats.fail(ABORTED);
            self.ready.signal();
        }
        let thread = self.handle.as_raw_handle();
        let wait = |ms| unsafe { WaitForSingleObject(thread, ms) } == 0;
        let mut exited = !self.current() && (phase == ONLINE || wait(grace));
        // Detach only from a handler that has begun, never from a call to come.
        while !exited && phase == RESETTING && !self.current() && unsafe { reset::pending(thread) }
        {
            exited = wait(1);
        }
        if exited {
            let _ = self.handle.join();
        } else {
            pin_module();
            // An ended worker has already released the device.
            if !matches!(phase, ENDED | RESETTING) {
                STALLED.lock().unwrap().push(self.handle);
            }
        }
    }
}
struct State {
    preferred: u32,
    hz: u32,
    inputs: bool,
    buffers: Option<Arc<Buffers>>,
    stats: Arc<Stats>,
    worker: Option<Worker>,
    stopping: bool,
}
impl State {
    fn size(&self) -> usize {
        self.buffers
            .as_ref()
            .map_or(128 << (self.preferred & 7), |b| b.n)
    }
    fn latency(&self) -> (i32, i32) {
        self.stats.latency(self.size(), self.inputs)
    }
    fn clear(&mut self) {
        self.buffers = None;
        self.inputs = self.preferred & 8 != 0;
        self.stats = Stats::configured(self.hz, self.preferred & 16 != 0);
    }
}
#[repr(C)]
struct Object {
    table: *const (),
    refs: AtomicU32,
    factory: bool,
    state: Mutex<State>,
}
impl Object {
    fn alloc(factory: bool) -> Ptr {
        OBJECTS.fetch_add(1, SeqCst);
        let preferred = if factory { 10 } else { panel::profile() };
        let table = if factory {
            std::ptr::from_ref(&FACTORY_API).cast()
        } else {
            std::ptr::from_ref(&API).cast()
        };
        Box::into_raw(Box::new(Self {
            table,
            refs: 1.into(),
            factory,
            state: Mutex::new(State {
                preferred,
                hz: 48000,
                inputs: preferred & 8 != 0,
                buffers: None,
                stats: Stats::configured(48000, preferred & 16 != 0),
                worker: None,
                stopping: false,
            }),
        }))
        .cast()
    }
    fn apply(&self, v: u32, device_changed: bool) -> bool {
        // Publish preference before calling the host. A synchronous reset can
        // immediately dispose and recreate buffers, so never hold the mutex here.
        let wanted = 128 << (v & 7);
        let (notify, changed) = {
            let mut s = self.state.lock().unwrap();
            s.preferred = v;
            let Some(buf) = &s.buffers else {
                s.clear();
                return true;
            };
            let changed =
                s.inputs != (v & 8 != 0) || s.stats.bypass != (v & 16 != 0) || device_changed;
            if !changed && buf.n == wanted {
                return true;
            }
            (buf.cb.msg, changed)
        };
        let Some(msg) = notify else { return false };
        unsafe {
            msg(3, 0, null_mut(), null_mut()) == 1
                || (!changed && msg(4, wanted as i32, null_mut(), null_mut()) == 1)
        }
    }
}
impl Drop for Object {
    fn drop(&mut self) {
        if let Some(worker) = self.state.get_mut().unwrap().worker.take() {
            worker.stop(GRACE_MS);
        }
        OBJECTS.fetch_sub(1, SeqCst);
    }
}
// ASIO/COM callers hold a live reference throughout every method and
// provide writable output parameters of the sizes specified by the ABI.
unsafe fn object<'a>(p: Ptr) -> &'a Object {
    &*p.cast::<Object>()
}
unsafe extern "system" fn query(p: Ptr, id: *const GUID, out: *mut Ptr) -> i32 {
    if out.is_null() {
        return E_POINTER;
    }
    *out = null_mut();
    if id.is_null() {
        return E_POINTER;
    }
    let iid = if object(p).factory { FACTORY } else { ID };
    if *id != iid && *id != UNKNOWN {
        return E_NOINTERFACE;
    }
    add(p);
    *out = p;
    0
}
unsafe extern "system" fn add(p: Ptr) -> u32 {
    object(p).refs.fetch_add(1, Relaxed) + 1
}
unsafe extern "system" fn release(p: Ptr) -> u32 {
    let n = object(p).refs.fetch_sub(1, AcqRel) - 1;
    if n == 0 {
        drop(Box::from_raw(p.cast::<Object>()));
    }
    n
}
unsafe extern "system" fn lock(_: Ptr, on: i32) -> i32 {
    if on != 0 {
        OBJECTS.fetch_add(1, SeqCst);
    } else {
        OBJECTS.fetch_sub(1, SeqCst);
    }
    0
}
unsafe extern "system" fn instance(_: Ptr, outer: Ptr, id: *const GUID, out: *mut Ptr) -> i32 {
    if out.is_null() {
        return E_POINTER;
    }
    *out = null_mut();
    if !outer.is_null() {
        return CLASS_E_NOAGGREGATION;
    }
    let p = Object::alloc(false);
    let hr = query(p, id, out);
    release(p);
    hr
}
#[no_mangle]
unsafe extern "system" fn DllGetClassObject(
    class: *const GUID,
    id: *const GUID,
    out: *mut Ptr,
) -> i32 {
    if out.is_null() {
        return E_POINTER;
    }
    *out = null_mut();
    if class.is_null() || *class != ID {
        return CLASS_E_CLASSNOTAVAILABLE;
    }
    let p = Object::alloc(true);
    let hr = query(p, id, out);
    release(p);
    hr
}
#[no_mangle]
extern "system" fn DllCanUnloadNow() -> i32 {
    (OBJECTS.load(SeqCst) != 0).into()
}
unsafe extern "system" fn init(_: Ptr, _: Ptr) -> i32 {
    1
}
unsafe extern "system" fn name(_: Ptr, out: *mut u8) {
    if !out.is_null() {
        c"UMC22 Pulse".as_ptr().cast::<u8>().copy_to(out, 12);
    }
}
unsafe extern "system" fn version(_: Ptr) -> i32 {
    40
}
unsafe extern "system" fn error(p: Ptr, out: *mut u8) {
    if out.is_null() {
        return;
    }
    let code = object(p).state.lock().unwrap().stats.status.load(Relaxed);
    let reason = if code as u32 == 0x80070490 {
        "Select the matching WASAPI card again in the ASIO panel."
    } else {
        "Check stereo format, USB, device availability and Windows microphone access."
    };
    let text = format!("UMC22 Pulse {code:08X}. {reason}\0");
    text.as_ptr().copy_to(out, text.len());
}
unsafe extern "system" fn start(p: Ptr) -> i32 {
    let (ready, phase, stats, notify) = {
        let mut s = object(p).state.lock().unwrap();
        if s.stopping || s.worker.as_ref().is_some_and(|w| !w.ended()) {
            return INVALID;
        }
        // A failed stream needs no explicit stop before the next start.
        if let Some(worker) = s.worker.take() {
            worker.stop(0);
        }
        let Some(buf) = s.buffers.clone() else {
            return INVALID;
        };
        if device_busy() {
            s.stats = Stats::configured(s.hz, s.stats.bypass);
            s.stats.status.store(PENDING, Relaxed);
            s.stats.fail(BUSY);
            return FAILED;
        }
        let (Ok(quit), Ok(ready)) = (Event::new(true), Event::new(true)) else {
            return FAILED;
        };
        let (quit, ready) = (Arc::new(quit), Arc::new(ready));
        let stats = Stats::configured(s.hz, s.stats.bypass);
        stats.minimum.store(u32::MAX, Relaxed);
        stats.status.store(PENDING, Relaxed);
        let notify = buf.cb.msg;
        let engine = Engine::new(buf, stats.clone(), quit.clone(), ready.clone());
        let phase = engine.phase.clone();
        let alive = Alive::new();
        let Ok(handle) = thread::Builder::new().name("Pulse".into()).spawn(move || {
            let _alive = alive;
            engine.run()
        }) else {
            return FAILED;
        };
        s.stats = stats.clone();
        s.worker = Some(Worker {
            quit,
            ready: ready.clone(),
            phase: phase.clone(),
            stats: stats.clone(),
            handle,
        });
        (ready, phase, stats, notify)
    };
    if !ready.wait(START_MS) {
        // One transition decides between the timeout and going online.
        if phase
            .compare_exchange(STARTING, CANCELLED, AcqRel, Acquire)
            .is_ok()
        {
            #[cfg(test)]
            mock::pause(mock::Point::TimedOut);
            stats.fail(TIMEOUT);
        } else {
            // The winner, online() or stop(), is about to publish the status.
            ready.wait(u32::MAX);
        }
    }
    // Only online() replaces PENDING with success.
    if stats.status.load(Relaxed) != 0 {
        halt(p, false, Some(&stats));
        return FAILED;
    }
    if stats.goal.load(Relaxed) != 0
        || stats.direct_out.load(Relaxed) != 0
        || stats.render_period.load(Relaxed) != 0
        || stats.capture_period.load(Relaxed) != 0
    {
        if let Some(msg) = notify {
            if msg(1, 6, null_mut(), null_mut()) != 0 {
                msg(6, 0, null_mut(), null_mut());
            }
        }
    }
    0
}
/// With `only`, leave a stream alone if the host has already replaced it.
unsafe fn halt(p: Ptr, clear: bool, only: Option<&Arc<Stats>>) -> i32 {
    let d = object(p);
    let mut s = d.state.lock().unwrap();
    if s.stopping {
        return INVALID;
    }
    if only.is_some_and(|stats| !Arc::ptr_eq(stats, &s.stats)) {
        return 0;
    }
    if let Some(worker) = s.worker.take() {
        if worker.current() && !worker.ended() {
            s.worker = Some(worker);
            return INVALID;
        }
        s.stopping = true;
        drop(s);
        worker.stop(GRACE_MS);
        s = d.state.lock().unwrap();
        s.stopping = false;
    }
    if clear {
        s.clear();
    }
    0
}
unsafe extern "system" fn stop(p: Ptr) -> i32 {
    halt(p, false, None)
}
unsafe extern "system" fn dispose(p: Ptr) -> i32 {
    halt(p, true, None)
}
unsafe extern "system" fn channels(p: Ptr, a: *mut i32, b: *mut i32) -> i32 {
    if a.is_null() || b.is_null() {
        return BAD;
    }
    *a = if object(p).state.lock().unwrap().inputs {
        2
    } else {
        0
    };
    *b = 2;
    0
}
unsafe extern "system" fn latency(p: Ptr, a: *mut i32, b: *mut i32) -> i32 {
    if a.is_null() || b.is_null() {
        return BAD;
    }
    (*a, *b) = object(p).state.lock().unwrap().latency();
    0
}
unsafe extern "system" fn sizes(p: Ptr, a: *mut i32, b: *mut i32, c: *mut i32, d: *mut i32) -> i32 {
    if [a, b, c, d].iter().any(|x| x.is_null()) {
        return BAD;
    }
    let n = 128 << (object(p).state.lock().unwrap().preferred & 7);
    *a = 128;
    *b = 2048;
    *c = n;
    *d = -1;
    0
}
unsafe extern "system" fn can_rate(p: Ptr, hz: f64) -> i32 {
    if !matches!(hz, 44100. | 48000.) {
        return -995;
    }
    let s = object(p).state.lock().unwrap();
    if s.worker.is_some() {
        return if hz == s.hz as f64 { 0 } else { -995 };
    }
    let inputs = s.buffers.as_ref().map_or(s.inputs, |b| b.recording());
    let n = s.size();
    let forced = s.buffers.as_ref().map_or(0, |b| b.test_backend);
    drop(s);
    if supported(hz as u32, inputs, n, forced) {
        0
    } else {
        -995
    }
}
fn supported(hz: u32, inputs: bool, n: usize, forced: u32) -> bool {
    if device_busy() {
        return false;
    }
    let (send, recv) = std::sync::mpsc::channel();
    let alive = Alive::new();
    let Ok(handle) = thread::Builder::new().spawn(move || unsafe {
        let _alive = alive;
        use windows::Win32::System::Com::*;
        if CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_err() {
            return;
        }
        let routes = Routes::select(forced, inputs, n);
        let ok = (routes.native && native::supports(hz))
            || (!cfg!(test)
                && (routes.exclusive || routes.shared)
                && wasapi::supports(hz, inputs, routes));
        CoUninitialize();
        let _ = send.send(ok);
    }) else {
        return false;
    };
    match recv.recv_timeout(std::time::Duration::from_secs(2)) {
        Ok(ok) => {
            let _ = handle.join();
            ok
        }
        Err(_) => {
            pin_module();
            STALLED.lock().unwrap().push(handle);
            false
        }
    }
}
unsafe extern "system" fn set_rate(p: Ptr, hz: f64) -> i32 {
    if can_rate(p, hz) != 0 {
        return -995;
    }
    let mut s = object(p).state.lock().unwrap();
    if s.hz != hz as u32 {
        if s.worker.is_some() || s.stopping {
            return INVALID;
        }
        s.hz = hz as u32;
        s.stats = Stats::configured(s.hz, s.stats.bypass);
    }
    0
}
unsafe extern "system" fn rate(p: Ptr, hz: *mut f64) -> i32 {
    if hz.is_null() {
        return BAD;
    }
    *hz = object(p).state.lock().unwrap().hz as f64;
    0
}
unsafe extern "system" fn clocks(_: Ptr, c: *mut Clock, n: *mut i32) -> i32 {
    if c.is_null() || n.is_null() || *n < 1 {
        return BAD;
    }
    *n = 1;
    let mut name = [0; 32];
    name[..8].copy_from_slice(b"Internal");
    *c = Clock {
        index: 0,
        channel: -1,
        group: -1,
        current: 1,
        name,
    };
    0
}
unsafe extern "system" fn clock(_: Ptr, i: i32) -> i32 {
    if i == 0 {
        0
    } else {
        BAD
    }
}
unsafe extern "system" fn position(p: Ptr, a: *mut Stamp, b: *mut Stamp) -> i32 {
    if a.is_null() || b.is_null() {
        return BAD;
    }
    let s = object(p).state.lock().unwrap();
    let (frame, ns) = s.stats.snapshot();
    *a = frame.into();
    *b = ns.into();
    if ns == 0
        || s.stats.status.load(Acquire) != 0
        || !s
            .worker
            .as_ref()
            .is_some_and(|w| w.phase.load(Acquire) == ONLINE)
    {
        return -996;
    }
    0
}
fn index(ch: i32, input: i32, enabled: bool) -> Option<usize> {
    if !(0..2).contains(&ch) || input != 0 && !enabled {
        return None;
    }
    Some(ch as usize + if input != 0 { 2 } else { 0 })
}
unsafe extern "system" fn channel(p: Ptr, c: *mut Channel) -> i32 {
    let Some(c) = c.as_mut() else { return BAD };
    let s = object(p).state.lock().unwrap();
    let Some(i) = index(c.ch, c.input, s.inputs) else {
        return BAD;
    };
    c.active = s.buffers.as_ref().is_some_and(|b| b.used[i]).into();
    c.kind = 19;
    c.group = 0;
    let name = [
        "UMC22 L",
        "UMC22 R",
        "Vocal 1 - MIC LINE",
        "Instrument 2 - INST",
    ][i];
    c.name = [0; 32];
    c.name[..name.len()].copy_from_slice(name.as_bytes());
    0
}
unsafe extern "system" fn create(
    p: Ptr,
    data: *mut Buffer,
    count: i32,
    n: i32,
    cb: *const Callbacks,
) -> i32 {
    let mut s = object(p).state.lock().unwrap();
    if s.buffers.is_some() {
        return INVALID;
    }
    if data.is_null()
        || cb.is_null()
        || { (*cb).swap }.is_none()
        || !(1..=4).contains(&count)
        || !matches!(n, 128 | 256 | 512 | 1024 | 2048)
    {
        return BAD;
    }
    let list = std::slice::from_raw_parts_mut(data, count as usize);
    let mut buf = Buffers::new(n as usize, *cb);
    let mut indices = [0; 4];
    for (b, i) in list.iter().zip(&mut indices) {
        let Some(k) = index(b.ch, b.input, s.inputs) else {
            return BAD;
        };
        if buf.used[k] {
            return BAD;
        }
        buf.used[k] = true;
        *i = k;
    }
    for (b, i) in list.iter_mut().zip(indices) {
        b.data = [buf.plane(i, 0).cast(), buf.plane(i, 1).cast()];
    }
    s.buffers = Some(Arc::new(buf));
    0
}
unsafe extern "system" fn control(p: Ptr) -> i32 {
    add(p);
    let result = panel::show(object(p));
    release(p);
    result
}
unsafe extern "system" fn future(p: Ptr, code: i32, out: Ptr) -> i32 {
    if out.is_null() {
        return UNSUPPORTED;
    }
    let mut s = object(p).state.lock().unwrap();
    if code == TEST_BACKEND {
        let mode = out.cast::<u32>().read_unaligned();
        if mode > 3 {
            return BAD;
        }
        if s.worker.is_some() {
            return INVALID;
        }
        let Some(buf) = s.buffers.as_mut().and_then(Arc::get_mut) else {
            return INVALID;
        };
        buf.test_backend = mode;
        return SUCCESS;
    }
    let t = &s.stats;
    let list: &[&AtomicU32] = match code {
        DIAGNOSTICS => &[&t.native_error[0], &t.native_error[1], &t.native_error[2]],
        0x554d4301 => &[&t.events, &t.minimum, &t.empty, &t.errors, &t.gaps],
        0x554d4303 => &[&t.discontinuities, &t.shortages, &t.overflows, &t.jumps],
        _ => return UNSUPPORTED,
    };
    for (i, x) in list.iter().enumerate() {
        out.cast::<u32>().add(i).write_unaligned(x.load(Relaxed));
    }
    SUCCESS
}
unsafe extern "system" fn output_ready(_: Ptr) -> i32 {
    UNSUPPORTED
}
#[cfg(test)]
mod mock;
