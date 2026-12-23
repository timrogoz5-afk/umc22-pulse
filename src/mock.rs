//! In-process ASIO device for start/stop and callback lifetime tests.
use crate::engine::{Event, BUSY, PENDING, RESETTING, TIMEOUT};
use crate::reset::UMC22_TEST_HOLD;
use crate::{asio::*, API};
use std::{
    sync::{
        atomic::{AtomicBool, AtomicI32, AtomicPtr, AtomicUsize, Ordering::*},
        Arc, Mutex, MutexGuard,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows::core::{IUnknown, Interface};

#[repr(C)]
struct Device {
    table: &'static Asio,
    planes: [Box<[i32; 48]>; 8],
    callbacks: Callbacks,
    stop: Arc<Event>,
    worker: Option<JoinHandle<()>>,
}
unsafe fn device<'a>(p: Ptr) -> &'a mut Device {
    &mut *p.cast::<Device>()
}
unsafe extern "system" fn release(p: Ptr) -> u32 {
    drop(Box::from_raw(p.cast::<Device>()));
    0
}
unsafe extern "system" fn sizes(_: Ptr, _: *mut i32, _: *mut i32, n: *mut i32, _: *mut i32) -> i32 {
    *n = 48;
    0
}
unsafe extern "system" fn channel(_: Ptr, c: *mut Channel) -> i32 {
    (*c).kind = 18;
    0
}
unsafe extern "system" fn latency(_: Ptr, a: *mut i32, b: *mut i32) -> i32 {
    *a = 96;
    *b = 281;
    0
}
unsafe extern "system" fn create(
    p: Ptr,
    b: *mut Buffer,
    count: i32,
    n: i32,
    cb: *const Callbacks,
) -> i32 {
    let d = device(p);
    if n != 48 {
        return -1;
    }
    d.callbacks = *cb;
    for i in 0..count as usize {
        (*b.add(i)).data = std::array::from_fn(|half| d.planes[i * 2 + half].as_mut_ptr().cast());
    }
    0
}
/// While set, start() hangs like a stuck vendor driver.
static GATE: Mutex<Option<Arc<Event>>> = Mutex::new(None);
/// The next stream asks for a reset shortly after going online, as on USB removal.
static FAULT: AtomicBool = AtomicBool::new(false);
static ENTERED: AtomicUsize = AtomicUsize::new(0);
unsafe extern "system" fn start(p: Ptr) -> i32 {
    ENTERED.fetch_add(1, SeqCst);
    let gate = GATE.lock().unwrap().clone();
    if let Some(gate) = gate {
        assert!(gate.wait(60000));
    }
    let d = device(p);
    let stop = d.stop.clone();
    let swap = { d.callbacks.swap }.unwrap();
    let msg = { d.callbacks.msg }.unwrap();
    let mut fault = FAULT.swap(false, SeqCst);
    let begin = Instant::now();
    d.worker = Some(thread::spawn(move || {
        let mut half = 0;
        while !stop.wait(1) {
            swap(half, 1);
            half ^= 1;
            // Past the 250 ms warm-up, so the failure hits a running stream.
            if fault && begin.elapsed() > Duration::from_millis(600) {
                fault = false;
                msg(3, 0, std::ptr::null_mut(), std::ptr::null_mut());
            }
        }
    }));
    0
}
unsafe extern "system" fn stop(p: Ptr) -> i32 {
    let d = device(p);
    d.stop.signal();
    d.worker.take().unwrap().join().unwrap();
    0
}
unsafe extern "system" fn dispose(_: Ptr) -> i32 {
    0
}
static TABLE: Asio = Asio {
    release,
    sizes,
    channel,
    latency,
    create,
    start,
    stop,
    dispose,
    ..API
};
pub fn open() -> Result<IUnknown, i32> {
    let d = Box::new(Device {
        table: &TABLE,
        planes: std::array::from_fn(|_| Box::new([0; 48])),
        callbacks: Callbacks::default(),
        stop: Arc::new(Event::new(true)?),
        worker: None,
    });
    Ok(unsafe { IUnknown::from_raw(Box::into_raw(d).cast()) })
}
/// Places where a test can hold a thread to force a particular interleaving.
#[derive(Clone, Copy, PartialEq)]
pub enum Point {
    /// The worker went online but has not published the status yet.
    Online,
    /// The worker published the failure but has not requested a reset yet.
    Ended,
    /// start() timed out but has not published the status yet.
    TimedOut,
}
struct Barrier {
    reached: Event,
    go: Event,
}
static BARRIER: Mutex<Option<(Point, Arc<Barrier>)>> = Mutex::new(None);
/// Hold the next thread that arrives at `point` until `go` is signalled.
fn arm(point: Point) -> Arc<Barrier> {
    let barrier = Arc::new(Barrier {
        reached: Event::new(true).unwrap(),
        go: Event::new(true).unwrap(),
    });
    *BARRIER.lock().unwrap() = Some((point, barrier.clone()));
    barrier
}
pub fn pause(point: Point) {
    let armed = BARRIER.lock().unwrap().take_if(|(at, _)| *at == point);
    if let Some((_, barrier)) = armed {
        barrier.reached.signal();
        assert!(barrier.go.wait(60000));
    }
}
static CALLS: AtomicUsize = AtomicUsize::new(0);
unsafe extern "system" fn count(_: i32, _: i32) {
    CALLS.fetch_add(1, Relaxed);
}
// The device, the module reference count and the counters are process-wide.
static SERIAL: Mutex<()> = Mutex::new(());
fn serial() -> MutexGuard<'static, ()> {
    let guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    CALLS.store(0, SeqCst);
    ENTERED.store(0, SeqCst);
    guard
}
fn until(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(10), "{what}");
        thread::sleep(Duration::from_millis(5));
    }
}
unsafe fn open_host(cb: &Callbacks) -> Ptr {
    let p = crate::Object::alloc(false);
    let mut b = stereo();
    assert_eq!((API.create)(p, b.as_mut_ptr(), 2, 128, cb), 0);
    p
}
fn hold() -> Arc<Event> {
    let gate = Arc::new(Event::new(true).unwrap());
    *GATE.lock().unwrap() = Some(gate.clone());
    gate
}
unsafe fn status(p: Ptr) -> i32 {
    crate::object(p)
        .state
        .lock()
        .unwrap()
        .stats
        .status
        .load(SeqCst)
}
unsafe fn plays(p: Ptr) {
    let before = CALLS.load(SeqCst);
    assert_eq!((API.start)(p), 0);
    until("stream runs", || CALLS.load(SeqCst) >= before + 3);
    assert_eq!((API.stop)(p), 0);
    silent();
}
fn silent() {
    let calls = CALLS.load(SeqCst);
    thread::sleep(Duration::from_millis(100));
    assert_eq!(CALLS.load(SeqCst), calls, "late callback");
}
#[test]
fn hung_start_is_bounded_and_recovers() {
    let _serial = serial();
    unsafe {
        let cb = Callbacks {
            swap: Some(count),
            ..Default::default()
        };
        let p = open_host(&cb);
        let gate = hold();
        let begin = Instant::now();
        assert_ne!((API.start)(p), 0);
        assert!(begin.elapsed() < Duration::from_secs(7));
        assert_eq!(status(p), TIMEOUT);
        // The stuck worker still owns the device: no instance may reopen it.
        let begin = Instant::now();
        assert_ne!((API.start)(p), 0);
        assert_eq!(status(p), BUSY);
        assert_eq!((API.dispose)(p), 0);
        assert_eq!((API.release)(p), 0);
        let p = open_host(&cb);
        assert_ne!((API.start)(p), 0);
        assert!(begin.elapsed() < Duration::from_secs(1));
        assert_eq!(ENTERED.load(SeqCst), 1);
        assert_eq!((API.release)(p), 0);
        // Without any host object the worker alone keeps the module in use.
        assert_ne!(crate::DllCanUnloadNow(), 0);
        *GATE.lock().unwrap() = None;
        gate.signal();
        until("worker exits", || crate::DllCanUnloadNow() == 0);
        until("device is free", || !crate::device_busy());
        assert_eq!(CALLS.load(SeqCst), 0, "late callback");
        let p = open_host(&cb);
        plays(p);
        assert_eq!((API.release)(p), 0);
        assert_eq!(crate::DllCanUnloadNow(), 0);
    }
}
#[test]
fn stop_interrupts_hung_start() {
    let _serial = serial();
    unsafe {
        let p = open_host(&Callbacks {
            swap: Some(count),
            ..Default::default()
        });
        let gate = hold();
        let addr = p as usize;
        let begin = Instant::now();
        let starter = thread::spawn(move || (API.start)(addr as Ptr));
        until("driver start entered", || ENTERED.load(SeqCst) == 1);
        assert_eq!((API.stop)(p), 0);
        assert_ne!(starter.join().unwrap(), 0);
        assert!(begin.elapsed() < Duration::from_secs(4));
        *GATE.lock().unwrap() = None;
        gate.signal();
        until("device is free", || !crate::device_busy());
        assert_eq!(CALLS.load(SeqCst), 0, "late callback");
        plays(p);
        assert_eq!((API.release)(p), 0);
        assert_eq!(crate::DllCanUnloadNow(), 0);
    }
}
static HOST: AtomicPtr<std::ffi::c_void> = AtomicPtr::new(std::ptr::null_mut());
static RESETS: AtomicUsize = AtomicUsize::new(0);
static RESULT: AtomicI32 = AtomicI32::new(0);
/// Start a stream that fails soon after going online.
unsafe fn start_failing(msg: Message) -> Ptr {
    RESETS.store(0, SeqCst);
    RESULT.store(i32::MIN, SeqCst);
    let p = open_host(&Callbacks {
        swap: Some(count),
        msg: Some(msg),
        ..Default::default()
    });
    HOST.store(p, SeqCst);
    FAULT.store(true, SeqCst);
    assert_eq!((API.start)(p), 0);
    p
}
/// Fail a running stream and wait until the host receives the reset request.
unsafe fn fail_stream(msg: Message) -> Ptr {
    let p = start_failing(msg);
    until("reset request", || RESETS.load(SeqCst) == 1);
    p
}
unsafe extern "system" fn restart_inside(code: i32, _: i32, _: Ptr, _: *mut f64) -> i32 {
    if code != 3 {
        return 0;
    }
    let p = HOST.load(SeqCst);
    RESETS.fetch_add(1, SeqCst);
    let mut failed = (API.stop)(p) | (API.dispose)(p);
    let calls = CALLS.load(SeqCst);
    let cb = Callbacks {
        swap: Some(count),
        msg: Some(restart_inside),
        ..Default::default()
    };
    let mut b = stereo();
    failed |= (API.create)(p, b.as_mut_ptr(), 2, 256, &cb);
    failed |= (CALLS.load(SeqCst) != calls) as i32;
    failed |= (API.start)(p);
    RESULT.store(failed, SeqCst);
    1
}
#[test]
fn reset_restarts_from_callback() {
    let _serial = serial();
    unsafe {
        let p = fail_stream(restart_inside);
        until("handler returns", || RESULT.load(SeqCst) != i32::MIN);
        assert_eq!(RESULT.load(SeqCst), 0);
        let calls = CALLS.load(SeqCst);
        until("stream runs", || CALLS.load(SeqCst) >= calls + 3);
        assert_eq!(status(p), 0);
        assert_eq!((API.stop)(p), 0);
        silent();
        plays(p);
        assert_eq!(RESETS.load(SeqCst), 1);
        assert_eq!((API.dispose)(p), 0);
        assert_eq!((API.release)(p), 0);
        until("module is free", || crate::DllCanUnloadNow() == 0);
    }
}
unsafe extern "system" fn release_inside(code: i32, _: i32, _: Ptr, _: *mut f64) -> i32 {
    if code == 3 {
        let p = HOST.load(SeqCst);
        RESULT.store((API.dispose)(p) | (API.release)(p) as i32, SeqCst);
        RESETS.fetch_add(1, SeqCst);
    }
    1
}
#[test]
fn reset_releases_driver_from_callback() {
    let _serial = serial();
    unsafe {
        fail_stream(release_inside);
        assert_eq!(RESULT.load(SeqCst), 0);
        until("module is free", || crate::DllCanUnloadNow() == 0);
        silent();
    }
}
unsafe extern "system" fn defer(code: i32, _: i32, _: Ptr, _: *mut f64) -> i32 {
    if code == 3 {
        RESETS.fetch_add(1, SeqCst);
    }
    1
}
#[test]
fn deferred_reset_restarts() {
    let _serial = serial();
    unsafe {
        // The usual order: note the request, then recreate on another thread.
        let p = fail_stream(defer);
        assert!(status(p) < 0);
        assert_eq!((API.stop)(p), 0);
        assert_eq!((API.dispose)(p), 0);
        assert_eq!((API.release)(p), 0);
        // A host may also start again without an explicit stop.
        let p = fail_stream(defer);
        plays(p);
        assert_eq!(RESETS.load(SeqCst), 1);
        assert_eq!((API.release)(p), 0);
        until("module is free", || crate::DllCanUnloadNow() == 0);
    }
}
unsafe extern "system" fn wait_for_ui(code: i32, _: i32, _: Ptr, _: *mut f64) -> i32 {
    if code == 3 {
        RESETS.fetch_add(1, SeqCst);
        // SendMessage to a UI thread that is itself inside stop().
        until("UI thread leaves stop", || RESULT.load(SeqCst) != i32::MIN);
    }
    1
}
#[test]
fn stop_does_not_deadlock_with_reset_handler() {
    let _serial = serial();
    unsafe {
        let p = fail_stream(wait_for_ui);
        let begin = Instant::now();
        let stopped = (API.stop)(p);
        RESULT.store(stopped, SeqCst);
        assert_eq!(stopped, 0);
        assert!(begin.elapsed() < Duration::from_secs(3));
        assert!(!crate::device_busy());
        plays(p);
        assert_eq!((API.release)(p), 0);
        until("module is free", || crate::DllCanUnloadNow() == 0);
    }
}
#[test]
fn no_reset_after_release() {
    let _serial = serial();
    unsafe {
        let barrier = arm(Point::Ended);
        let p = start_failing(defer);
        assert!(barrier.reached.wait(10000));
        // The worker is preempted for longer than stop() is willing to wait.
        assert_eq!((API.stop)(p), 0);
        assert_eq!((API.dispose)(p), 0);
        assert_eq!((API.release)(p), 0);
        assert_eq!(RESETS.load(SeqCst), 0);
        barrier.go.signal();
        until("module is free", || crate::DllCanUnloadNow() == 0);
        assert_eq!(RESETS.load(SeqCst), 0, "reset after release");
    }
}
#[test]
fn stop_waits_for_claimed_reset() {
    let _serial = serial();
    unsafe {
        UMC22_TEST_HOLD.store(1, SeqCst);
        let p = start_failing(defer);
        let phase = {
            let state = crate::object(p).state.lock().unwrap();
            state.worker.as_ref().unwrap().phase.clone()
        };
        until("reset is claimed", || phase.load(SeqCst) == RESETTING);
        // The worker is preempted right before the call. The host is not inside
        // the handler, so stop() must outlast its usual limit.
        let addr = p as usize;
        let stopper = thread::spawn(move || (API.stop)(addr as Ptr));
        thread::sleep(Duration::from_millis(crate::GRACE_MS as u64 + 500));
        let returned = stopper.is_finished();
        let resets = RESETS.load(SeqCst);
        UMC22_TEST_HOLD.store(0, SeqCst);
        assert_eq!(stopper.join().unwrap(), 0);
        assert!(!returned, "stop returned before the call");
        assert_eq!(resets, 0);
        assert_eq!((API.dispose)(p), 0);
        assert_eq!((API.release)(p), 0);
        until("module is free", || crate::DllCanUnloadNow() == 0);
        assert_eq!(RESETS.load(SeqCst), 1);
    }
}
#[test]
fn online_beats_timeout() {
    let _serial = serial();
    unsafe {
        let p = open_host(&Callbacks {
            swap: Some(count),
            ..Default::default()
        });
        let barrier = arm(Point::Online);
        let addr = p as usize;
        let begin = Instant::now();
        let starter = thread::spawn(move || (API.start)(addr as Ptr));
        assert!(barrier.reached.wait(10000));
        // Hold the worker past the deadline, before it reports success.
        let deadline = Duration::from_millis(crate::START_MS as u64 + 500);
        thread::sleep(deadline.saturating_sub(begin.elapsed()));
        let status_before = status(p);
        let returned = starter.is_finished();
        barrier.go.signal();
        assert_eq!(starter.join().unwrap(), 0);
        assert_eq!(status_before, PENDING);
        assert!(!returned);
        assert_eq!(status(p), 0);
        until("stream runs", || CALLS.load(SeqCst) >= 3);
        assert_eq!((API.stop)(p), 0);
        silent();
        assert_eq!((API.release)(p), 0);
        assert_eq!(crate::DllCanUnloadNow(), 0);
    }
}
#[test]
fn timeout_beats_online() {
    let _serial = serial();
    unsafe {
        let p = open_host(&Callbacks {
            swap: Some(count),
            ..Default::default()
        });
        let gate = hold();
        let barrier = arm(Point::TimedOut);
        let addr = p as usize;
        let starter = thread::spawn(move || (API.start)(addr as Ptr));
        assert!(barrier.reached.wait(10000));
        // The driver recovers after the deadline, before start() cleans up.
        *GATE.lock().unwrap() = None;
        gate.signal();
        until("worker exits", || {
            let state = crate::object(p).state.lock().unwrap();
            state.worker.as_ref().unwrap().handle.is_finished()
        });
        barrier.go.signal();
        assert_ne!(starter.join().unwrap(), 0);
        assert_eq!(status(p), TIMEOUT);
        assert_eq!(CALLS.load(SeqCst), 0, "late callback");
        assert!(!crate::device_busy());
        plays(p);
        assert_eq!((API.release)(p), 0);
        assert_eq!(crate::DllCanUnloadNow(), 0);
    }
}
#[test]
fn start_stop_restart() {
    let _serial = serial();
    unsafe {
        assert_eq!(crate::DllCanUnloadNow(), 0);
        let p = crate::Object::alloc(false);
        let mut b = stereo();
        let cb = Callbacks {
            swap: Some(count),
            ..Default::default()
        };
        assert_eq!((API.create)(p, b.as_mut_ptr(), 2, 128, &cb), 0);
        for _ in 0..2 {
            CALLS.store(0, Relaxed);
            assert_eq!((API.start)(p), 0);
            assert_ne!((API.start)(p), 0);
            for _ in 0..100 {
                if CALLS.load(Relaxed) >= 3 {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            assert_eq!((API.stop)(p), 0);
            let calls = CALLS.load(Relaxed);
            assert!(calls >= 3);
            let (mut a, mut out) = (0, 0);
            (API.latency)(p, &mut a, &mut out);
            assert_eq!(out, 617);
            let mut pos = Stamp(0, 0);
            let mut time = Stamp(0, 0);
            (API.position)(p, &mut pos, &mut time);
            assert_eq!(pos.1 as usize, 128 * calls);
            assert_ne!((time.0, time.1), (0, 0));
        }
        assert_eq!((API.dispose)(p), 0);
        assert_ne!(crate::DllCanUnloadNow(), 0);
        assert_eq!((API.release)(p), 0);
        assert_eq!(crate::DllCanUnloadNow(), 0);
    }
}
