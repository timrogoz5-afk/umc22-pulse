//! Explicit analog test only. Never copy input to output.
mod common;
use common::Host;
use std::{
    sync::atomic::{AtomicPtr, AtomicU32, AtomicUsize, Ordering::*},
    time::{Duration, Instant},
};
use umc22pulse::asio::*;

const INTERVAL: usize = 24000;
const REPEATS: usize = 5;
const TOTAL: usize = (REPEATS + 1) * INTERVAL;
const LEN: usize = 511;
static INPUT: [AtomicPtr<f32>; 2] = [const { AtomicPtr::new(std::ptr::null_mut()) }; 2];
static OUTPUT: [AtomicPtr<f32>; 2] = [const { AtomicPtr::new(std::ptr::null_mut()) }; 2];
static CAPTURE: [AtomicU32; TOTAL] = [const { AtomicU32::new(0) }; TOTAL];
static SIZE: AtomicUsize = AtomicUsize::new(0);
static CURSOR: AtomicUsize = AtomicUsize::new(0);

const fn signal() -> [f32; LEN] {
    let mut state = 1u32;
    let mut samples = [0.; LEN];
    let mut i = 0;
    while i < LEN {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        samples[i] = if state & 1 == 0 { 0.03 } else { -0.03 };
        i += 1;
    }
    samples
}
const PROBE: [f32; LEN] = signal();
unsafe extern "system" fn swap(i: i32, _: i32) {
    let start = CURSOR.load(Relaxed);
    let input = INPUT[i as usize].load(Relaxed);
    let output = OUTPUT[i as usize].load(Relaxed);
    let n = SIZE.load(Relaxed);
    for j in 0..n {
        let k = start + j;
        if k >= TOTAL {
            break;
        }
        CAPTURE[k].store((*input.add(j)).to_bits(), Relaxed);
        if k >= INTERVAL && k % INTERVAL < LEN {
            *output.add(j) = PROBE[k % INTERVAL]
        }
    }
    CURSOR.store(start + n, Release);
}
fn detect(samples: &[f32]) -> Option<usize> {
    let mut best = (0., 0);
    for (lag, window) in samples.windows(LEN).enumerate() {
        let mut dot = 0.;
        let mut energy = 0.;
        for (x, y) in window.iter().zip(PROBE) {
            dot += x * y;
            energy += x * x;
        }
        if energy < 1e-8 {
            continue;
        }
        let score = dot.abs() / (energy * LEN as f32 * 0.0009).sqrt();
        if score > best.0 {
            best = (score, lag)
        }
    }
    (best.0 > 0.35).then_some(best.1)
}
unsafe fn measure(mode: u32, n: i32, hz: u32) -> Result<(), &'static str> {
    let h = Host::load(false);
    debug_assert!(matches!(h.size(), 128 | 256 | 512 | 1024 | 2048));
    let (p, a) = (h.p, h.api);
    if h.channels().0 != 2 {
        return Err("enable inputs in Settings");
    }
    let mut buf = stereo();
    let cb = Callbacks {
        swap: Some(swap),
        ..Default::default()
    };
    if (a.create)(p, buf.as_mut_ptr(), 4, n, &cb) != 0 {
        return Err("buffers");
    }
    if (a.future)(p, TEST_BACKEND, (&mode as *const u32).cast_mut().cast()) != SUCCESS {
        return Err("DLL mismatch");
    }
    if hz != 48000 && (a.set_rate)(p, hz as f64) != 0 {
        return Err("rate unavailable");
    }
    for i in 0..2 {
        INPUT[i].store(buf[2].data[i].cast(), Relaxed);
        OUTPUT[i].store(buf[0].data[i].cast(), Relaxed);
    }
    SIZE.store(n as usize, Relaxed);
    CURSOR.store(0, Relaxed);
    if (a.start)(p) != 0 {
        return Err("mode unavailable");
    }
    let start = Instant::now();
    while CURSOR.load(Acquire) < TOTAL && start.elapsed() < Duration::from_secs(6) {
        std::thread::sleep(Duration::from_millis(20))
    }
    let (mut input, mut output) = (0, 0);
    if (a.stop)(p) != 0
        || CURSOR.load(Acquire) < TOTAL
        || (a.latency)(p, &mut input, &mut output) != 0
    {
        return Err("stream interrupted");
    }
    let mut stats = [0u32; 5];
    if (a.future)(p, 0x554d4301, stats.as_mut_ptr().cast()) != SUCCESS || stats[2..] != [0, 0, 0] {
        return Err("dropouts or stream error");
    }
    drop(h);
    let mut delays = Vec::new();
    for chunk in CAPTURE[INTERVAL..].as_chunks::<INTERVAL>().0 {
        let samples: Vec<_> = chunk
            .iter()
            .map(|x| f32::from_bits(x.load(Relaxed)))
            .collect();
        delays.push(detect(&samples).ok_or("no reliable return signal")? as i32);
    }
    delays.sort_unstable();
    let measured = delays[REPEATS / 2];
    let reported = input + output;
    println!("measured {measured}, reported {reported} ({input}+{output}), error {:+}, spread {}, repeats {delays:?} frames",measured-reported,delays[REPEATS-1]-delays[0]);
    Ok(())
}
fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) != Some("--analog") {
        eprintln!("Connect LEFT OUT to LINE 1, disable direct monitoring and phantom power, disconnect speakers and headphones, lower gain. Run Loopback --analog [44100] to emit test bursts.");
        return;
    }
    let hz = if args.get(1).is_some_and(|s| s == "44100") {
        44100
    } else {
        48000
    };
    let mut ok = false;
    for (mode, name) in [(1, "ASIO"), (2, "Shared"), (3, "Exclusive")] {
        for n in [128, 256, 512, 1024, 2048] {
            if mode == 3 && n > 256 {
                continue;
            }
            print!("{name} {hz} Hz {n}: ");
            match unsafe { measure(mode, n, hz) } {
                Ok(()) => ok = true,
                Err(reason) => println!("{reason}"),
            }
        }
    }
    if !ok {
        std::process::exit(1)
    }
}
#[test]
fn known_delays() {
    let mut capture = vec![0.; INTERVAL];
    assert_eq!(detect(&capture), None);
    for lag in [0, 841, 10240] {
        capture.fill(0.);
        for (x, y) in capture[lag..].iter_mut().zip(PROBE) {
            *x = -0.2 * y;
        }
        assert_eq!(detect(&capture), Some(lag));
    }
}
