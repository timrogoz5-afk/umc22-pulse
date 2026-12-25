use super::Host;
use std::{
    ffi::CStr,
    sync::atomic::{AtomicPtr, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed},
    time::Duration,
};
use umc22pulse::asio::*;
use windows_sys::Win32::System::Performance::*;
static INPUT: [[AtomicPtr<f32>; 2]; 2] =
    [const { [const { AtomicPtr::new(std::ptr::null_mut()) }; 2] }; 2];
static PEAK: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
static SIZE: AtomicUsize = AtomicUsize::new(0);
static CALLS: AtomicU64 = AtomicU64::new(0);
static FIRST: AtomicU64 = AtomicU64::new(0);
static LAST: AtomicU64 = AtomicU64::new(0);
static LOAD: AtomicU64 = AtomicU64::new(0);

unsafe fn now() -> u64 {
    let mut t = 0;
    QueryPerformanceCounter(&mut t);
    t as u64
}
unsafe extern "system" fn swap(i: i32, _: i32) {
    let t = now();
    if CALLS.fetch_add(1, Relaxed) == 0 {
        FIRST.store(t, Relaxed);
    }
    LAST.store(t, Relaxed);
    for (planes, peak) in INPUT.iter().zip(&PEAK) {
        let ptr = planes[i as usize].load(Relaxed);
        if !ptr.is_null() {
            let samples = std::slice::from_raw_parts(ptr, SIZE.load(Relaxed));
            let level = samples
                .iter()
                .filter(|v| v.is_finite())
                .fold(0f32, |a, x| a.max(x.abs()));
            peak.fetch_max(level.to_bits(), Relaxed);
        }
    }
    let end = t + LOAD.load(Relaxed);
    while now() < end {
        std::hint::spin_loop();
    }
}
pub unsafe fn run(mic: bool) -> bool {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let mode = args.first().map_or("", String::as_str);
    let h = Host::load(mic && mode == "installed");
    let p = h.p;
    let api = h.api;
    if !mic && mode == "panel" {
        return (api.panel)(p) == 0;
    }
    if args.iter().any(|a| a == "44100") && (api.set_rate)(p, 44100.) != 0 {
        eprintln!("44100 Hz unavailable");
        return false;
    }
    let mut hz = 0.;
    if (api.rate)(p, &mut hz) != 0 {
        return false;
    }
    println!("{hz} Hz");
    let (ins, outs) = h.channels();
    println!(
        "Pulse {}, ASIO inputs {ins}, outputs {outs}, buffer {}",
        (api.version)(p),
        h.size()
    );
    let duplex = mic || matches!(mode, "input" | "small-inputs");
    if duplex {
        if ins != 2 {
            eprintln!("Enable inputs in Settings first.");
            return false;
        }
        for i in 0..2 {
            let mut c = Channel {
                ch: i,
                input: 1,
                ..Default::default()
            };
            if (api.channel)(p, &mut c) != 0 || c.kind != 19 {
                return false;
            }
            println!(
                "Input {}: {}",
                i + 1,
                CStr::from_ptr(c.name.as_ptr().cast()).to_string_lossy()
            );
        }
    }
    if mic && args.iter().any(|a| a == "list") {
        return true;
    }
    let profiles = if mic {
        1
    } else {
        match mode {
            "small-inputs" => 2,
            "load" => 3,
            "profiles" => 5,
            _ => 1,
        }
    };
    let mut freq = 0;
    QueryPerformanceFrequency(&mut freq);
    let mut ok = true;
    for profile in 0..profiles {
        let n = if profiles == 1 {
            h.size()
        } else {
            128 << profile
        };
        let mut buf = stereo();
        let callbacks = Callbacks {
            swap: Some(swap),
            ..Default::default()
        };
        if (api.create)(
            p,
            buf.as_mut_ptr(),
            if duplex { 4 } else { 2 },
            n,
            &callbacks,
        ) != 0
        {
            return false;
        }
        SIZE.store(n as usize, Relaxed);
        if mic {
            for ch in 0..2 {
                for (slot, ptr) in INPUT[ch].iter().zip(buf[ch + 2].data) {
                    slot.store(ptr.cast(), Relaxed);
                }
            }
            println!("Speak for 5 seconds. No recording or monitoring.");
        }
        if matches!(mode, "load" | "small-inputs") {
            LOAD.store(freq as u64 * n as u64 * 3 / (hz as u64 * 10), Relaxed);
        }
        for _ in 0..if mic { 1 } else { 2 } {
            CALLS.store(0, Relaxed);
            let result = (api.start)(p);
            let mut diag = [0u32; 3];
            if (api.future)(p, DIAGNOSTICS, diag.as_mut_ptr().cast()) != SUCCESS {
                return false;
            }
            if diag[0] != 0 {
                println!("{}", diagnostic(diag));
            }
            if result != 0 {
                let mut msg = [0; 124];
                (api.error)(p, msg.as_mut_ptr());
                eprintln!("{}", CStr::from_ptr(msg.as_ptr().cast()).to_string_lossy());
                return false;
            }
            std::thread::sleep(Duration::from_secs(if mic { 5 } else { 4 }));
            if (api.stop)(p) != 0 {
                return false;
            }
            let mut stats = [0u32; 5];
            let mut details = [0u32; 4];
            if (api.future)(p, 0x554d4301, stats.as_mut_ptr().cast()) != SUCCESS {
                return false;
            }
            if duplex {
                if (api.future)(p, 0x554d4303, details.as_mut_ptr().cast()) != SUCCESS {
                    return false;
                }
                println!("Discontinuities, shortages, overflows, jumps: {details:?}");
            }
            let (mut a, mut b) = (0, 0);
            (api.latency)(p, &mut a, &mut b);
            let calls = CALLS.load(Relaxed);
            let elapsed =
                LAST.load(Relaxed).saturating_sub(FIRST.load(Relaxed)) as f64 / freq as f64;
            let delta = (calls as f64 - 1.) * n as f64 - elapsed * hz;
            let [events, min, empty, errors, gaps] = stats;
            let output = if min == u32::MAX {
                "padding/empty unavailable".to_string()
            } else {
                format!("min padding {min}, empty {empty}")
            };
            println!("{n} frames / latency {a} + {b}, {calls} calls in {elapsed:.3}s, events {events}, {output}, errors {errors}, input gaps {gaps}, delta {delta:.0}");
            ok &= errors == 0 && gaps == 0 && empty == 0;
            if mic {
                for (i, x) in PEAK.iter().enumerate() {
                    let v = f32::from_bits(x.load(Relaxed));
                    if v > 0. {
                        println!("Input {} peak {:.1} dBFS", i + 1, 20. * v.log10());
                    } else {
                        println!("Input {}: digital silence", i + 1);
                    }
                }
                ok &= calls * n as u64 >= (hz * 4.5) as u64 && PEAK[0].load(Relaxed) > 0;
            } else {
                ok &= (3.7..=4.5).contains(&elapsed) && delta.abs() <= (n + 1440) as f64;
            }
        }
        if (api.dispose)(p) != 0 {
            return false;
        }
    }
    ok
}
