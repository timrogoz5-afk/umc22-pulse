use crate::{asio::Ptr, engine::*};
use std::{
    collections::VecDeque,
    ptr::null_mut,
    sync::atomic::Ordering::Relaxed,
    time::{Duration, Instant},
};
use windows::{
    core::{Interface, Result, GUID},
    Win32::{
        Devices::FunctionDiscovery::PKEY_Device_ContainerId,
        Foundation::{E_FAIL, HANDLE},
        Media::Audio::*,
        System::Com::*,
    },
};
use windows_sys::Win32::System::Threading::WaitForMultipleObjects;

// USB Audio CODEC is a generic display name. Pair both endpoints to one
// physical PCM2902 container, even after a driver change or localization.
fn containers() -> Vec<String> {
    use windows_sys::{w, Win32::System::Registry::*};
    let mut ids = Vec::new();
    unsafe {
        let mut key = null_mut();
        if RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            w!("SYSTEM\\CurrentControlSet\\Enum\\USB\\VID_08BB&PID_2902"),
            0,
            KEY_ENUMERATE_SUB_KEYS | KEY_QUERY_VALUE,
            &mut key,
        ) != 0
        {
            return ids;
        }
        for index in 0.. {
            let mut sub = [0u16; 256];
            if RegEnumKeyExW(
                key,
                index,
                sub.as_mut_ptr(),
                &mut 255,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
            ) != 0
            {
                break;
            }
            let mut id = [0u16; 40];
            if RegGetValueW(
                key,
                sub.as_ptr(),
                w!("ContainerID"),
                RRF_RT_REG_SZ,
                null_mut(),
                id.as_mut_ptr().cast(),
                &mut 80,
            ) == 0
            {
                let v = String::from_utf16_lossy(&id[..38]);
                if v.starts_with('{')
                    && v.ends_with('}')
                    && v != "{00000000-0000-0000-0000-000000000000}"
                {
                    ids.push(v);
                }
            }
        }
        RegCloseKey(key);
    }
    ids
}
fn matches_device(ids: &[String], id: &str) -> bool {
    ids.iter().any(|v| v.eq_ignore_ascii_case(id))
}
unsafe fn endpoint(
    devices: &IMMDeviceEnumerator,
    flow: EDataFlow,
    ids: &[String],
) -> Result<(IMMDevice, String)> {
    let list = devices.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)?;
    let mut found = None;
    for i in 0..list.GetCount()? {
        let device = list.Item(i)?;
        let Ok(value) = device
            .OpenPropertyStore(STGM_READ)
            .and_then(|store| store.GetValue(&PKEY_Device_ContainerId))
        else {
            continue;
        };
        let id = value.to_string();

        if matches_device(ids, &id) {
            if found.is_some() {
                return Err(E_FAIL.into());
            }
            found = Some((device, id));
        }
    }
    found.ok_or(E_FAIL.into())
}
fn short_period(min: u32, step: u32, max: u32) -> Option<u32> {
    if step == 0 || step > 480 || min >= 480 {
        return None;
    }
    let period = min.max(144).div_ceil(step) * step;
    (period < 480 && period <= max).then_some(period)
}
unsafe fn open(
    dev: IMMDevice,
    event: &Event,
    frames: usize,
    period: &std::sync::atomic::AtomicU32,
    low: bool,
) -> Result<IAudioClient> {
    let mut client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
    let fmt = client.GetMixFormat()?;
    let f = *fmt;
    let float = f.wFormatTag == 3
        || (f.wFormatTag == 0xfffe && f.cbSize >= 22 && {
            let sub = (*fmt.cast::<WAVEFORMATEXTENSIBLE>()).SubFormat;
            sub == GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71)
        });
    let result = if float
        && f.nChannels == 2
        && f.nSamplesPerSec == 48000
        && f.wBitsPerSample == 32
        && f.nBlockAlign == 8
    {
        // A shared endpoint may be locked to another period by a running app.
        // Retry with a fresh client and the normal shared buffer in that case.
        let fast = || -> Result<u32> {
            if !low {
                return Err(E_FAIL.into());
            }
            let c = client.cast::<IAudioClient3>()?;
            let (mut default, mut step, mut min, mut max) = (0, 0, 0, 0);
            c.GetSharedModeEnginePeriod(fmt, &mut default, &mut step, &mut min, &mut max)?;
            let p = short_period(min, step, max).ok_or(E_FAIL)?;
            c.InitializeSharedAudioStream(AUDCLNT_STREAMFLAGS_EVENTCALLBACK, p, fmt, None)?;
            Ok(p)
        };
        if let Ok(p) = fast() {
            period.store(p, Relaxed);
            Ok(())
        } else {
            (|| -> Result<()> {
                if low {
                    client = dev.Activate(CLSCTX_ALL, None)?;
                }
                client.Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                    frames as i64 * 10000000 / 48000,
                    0,
                    fmt,
                    None,
                )
            })()
        }
    } else {
        Err(AUDCLNT_E_UNSUPPORTED_FORMAT.into())
    };
    CoTaskMemFree(Some(fmt.cast()));
    result?;
    client.SetEventHandle(HANDLE(event.0))?;
    Ok(client)
}
struct Stream(IAudioClient);
impl Drop for Stream {
    fn drop(&mut self) {
        unsafe {
            let _ = self.0.Stop();
        }
    }
}
struct Capture {
    fifo: VecDeque<Frame>,
    next: Option<u64>,
    primed: bool,
}
impl Capture {
    fn fill(&mut self, e: &mut Engine, offset: &mut usize, mut dst: &mut [Frame]) {
        let n = e.buffers.n;
        while !dst.is_empty() {
            if *offset == n {
                self.mix(e);
                *offset = 0;
            }
            let take = dst.len().min(n - *offset);
            dst[..take].copy_from_slice(&e.block[*offset..*offset + take]);
            *offset += take;
            dst = &mut dst[take..];
        }
    }
    unsafe fn drain(
        &mut self,
        src: &IAudioCaptureClient,
        n: usize,
        s: &Stats,
        pcm: bool,
    ) -> Result<()> {
        for _ in 0..16 {
            if !pcm && src.GetNextPacketSize()? == 0 {
                break;
            }
            let (mut data, mut count, mut flags, mut pos) = (null_mut(), 0, 0, 0);
            src.GetBuffer(&mut data, &mut count, &mut flags, Some(&mut pos), None)?;
            if count == 0 {
                break;
            }
            if let Some(expected) = self.next {
                if pos != expected {
                    s.jumps.fetch_add(1, Relaxed);
                }
                if flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0 {
                    s.gap(&s.discontinuities);
                }
            }
            self.next = Some(pos.wrapping_add(count as u64));
            for i in 0..count as usize {
                if self.fifo.len() == CAP {
                    self.fifo.drain(..n);
                    s.gap(&s.overflows);
                }
                let x = if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    [0.; 2]
                } else if pcm {
                    data.cast::<[i16; 2]>()
                        .add(i)
                        .read_unaligned()
                        .map(|v| v as f32 / 32768.)
                } else {
                    data.cast::<Frame>().add(i).read_unaligned()
                };
                self.fifo.push_back(x);
            }
            src.ReleaseBuffer(count)?;
            if pcm {
                break;
            }
        }
        Ok(())
    }
    fn mix(&mut self, e: &mut Engine) {
        let n = e.buffers.n;
        if self.fifo.len() >= n + e.stats.input_reserve(n) {
            self.primed = true;
        }
        if self.primed && self.fifo.len() < n {
            e.stats.gap(&e.stats.shortages);
            self.primed = false;
        }
        e.mix(|| {
            if self.primed {
                self.fifo.pop_front().unwrap_or_default()
            } else {
                [0.; 2]
            }
        });
    }
}
#[derive(Debug, PartialEq)]
enum Wake {
    Quit,
    Render,
    Capture,
}
const STALL: Duration = Duration::from_millis(2000);
// Time since the endpoint last accepted a block. Capture packets keep waking
// the worker, so they must neither restart nor hide this deadline.
struct Watchdog(Instant);
impl Watchdog {
    fn new() -> Self {
        Self(Instant::now())
    }
    fn progress(&mut self) {
        self.0 = Instant::now();
    }
    fn check(&self) -> Result<()> {
        if self.0.elapsed() >= STALL {
            return Err(E_FAIL.into());
        }
        Ok(())
    }
    /// `waits` holds quit, render and, when recording, capture events.
    fn wait(&self, waits: &[Ptr]) -> Result<Wake> {
        // Round up: a sub-millisecond remainder must not become a busy poll.
        let left = STALL
            .saturating_sub(self.0.elapsed())
            .as_micros()
            .div_ceil(1000);
        match unsafe { WaitForMultipleObjects(waits.len() as u32, waits.as_ptr(), 0, left as u32) }
        {
            0 => Ok(Wake::Quit),
            // A late tick may still make progress. The caller decides.
            1 => Ok(Wake::Render),
            2 => self.check().map(|_| Wake::Capture),
            _ => Err(E_FAIL.into()),
        }
    }
}

// Exclusive event streams exchange a whole PCM16 packet on each event.
// Keep the ASIO block size independent of the USB packet size.
unsafe fn pcm_stream(dev: IMMDevice, event: &Event) -> Result<(Stream, usize)> {
    let c: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
    let fmt = WAVEFORMATEX {
        wFormatTag: 1,
        nChannels: 2,
        nSamplesPerSec: 48000,
        nAvgBytesPerSec: 192000,
        nBlockAlign: 4,
        wBitsPerSample: 16,
        cbSize: 0,
    };
    let mut min = 0;
    c.GetDevicePeriod(None, Some(&mut min))?;
    let duration = min.max(30000);
    c.Initialize(
        AUDCLNT_SHAREMODE_EXCLUSIVE,
        AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
        duration,
        duration,
        &fmt,
        None,
    )?;
    c.SetEventHandle(HANDLE(event.0))?;
    let frames = c.GetBufferSize()? as usize;
    if !(1..=480).contains(&frames) {
        return Err(E_FAIL.into());
    }
    Ok((Stream(c), frames))
}

pub unsafe fn exclusive(e: &mut Engine) -> Result<()> {
    let d: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let (render, id) = endpoint(&d, eRender, &containers())?;
    let input = endpoint(&d, eCapture, &[id])?.0;
    let tick = Event::new(false).map_err(|_| E_FAIL)?;
    let capture = Event::new(false).map_err(|_| E_FAIL)?;
    let (out, packet) = pcm_stream(render, &tick)?;
    let (mic, chunk) = pcm_stream(input, &capture)?;
    let sink: IAudioRenderClient = out.0.GetService()?;
    let src: IAudioCaptureClient = mic.0.GetService()?;
    let n = e.buffers.n;
    let mut offset = n;
    let mut staging = vec![[0.; 2]; packet];
    let mut queue = Capture {
        fifo: VecDeque::with_capacity(CAP),
        next: None,
        primed: false,
    };
    sink.GetBuffer(packet as u32)?;
    sink.ReleaseBuffer(packet as u32, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
    mic.0.Start()?;
    out.0.Start()?;
    let stats = e.stats.clone();
    stats.exclusive.store(true, Relaxed);
    stats.capture_period.store(chunk as u32, Relaxed);
    stats.direct_in.store((n + 2 * chunk) as u32, Relaxed);
    stats
        .direct_out
        .store((2 * packet + DELAY + n / 2) as u32, Relaxed);
    if !e.online() {
        return Ok(());
    }
    let waits = [e.quit.0, tick.0, capture.0];
    let mut watchdog = Watchdog::new();
    loop {
        match watchdog.wait(&waits)? {
            Wake::Quit => return Ok(()),
            Wake::Capture => queue.drain(&src, n, &stats, true)?,
            Wake::Render => {
                // Consume simultaneous input before mixing this packet.
                if capture.wait(0) {
                    queue.drain(&src, n, &stats, true)?;
                }
                queue.fill(e, &mut offset, &mut staging);
                let bytes = sink.GetBuffer(packet as u32)?;
                for (i, x) in staging.iter().enumerate() {
                    bytes
                        .cast::<[i16; 2]>()
                        .add(i)
                        .write_unaligned(x.map(|v| (v * 32768.).round() as i16));
                }
                sink.ReleaseBuffer(packet as u32, 0)?;
                watchdog.progress();
                stats.events.fetch_add(1, Relaxed);
            }
        }
    }
}
pub unsafe fn run(e: &mut Engine) -> Result<()> {
    let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let tick = Event::new(false).map_err(|_| E_FAIL)?;
    let capture = Event::new(false).map_err(|_| E_FAIL)?;
    let n = e.buffers.n;
    let stats = e.stats.clone();
    let (render, id) = endpoint(&devices, eRender, &containers())?;
    let out = Stream(open(
        render,
        &tick,
        stats.target(n).max(1440),
        &stats.render_period,
        n < 512,
    )?);
    let sink: IAudioRenderClient = out.0.GetService()?;
    let input = if e.buffers.recording() {
        let stream = Stream(open(
            endpoint(&devices, eCapture, &[id])?.0,
            &capture,
            4800,
            &stats.capture_period,
            n < 512,
        )?);
        let src: IAudioCaptureClient = stream.0.GetService()?;
        stream.0.Start()?;
        Some((stream, src))
    } else {
        None
    };
    let capacity = out.0.GetBufferSize()? as usize;
    let period = stats.period();
    let adaptive = n < 512 && capacity >= 3 * period;
    let mut goal = if adaptive {
        3 * period
    } else {
        capacity.min(stats.target(n))
    };
    let mut staging = vec![[0.; 2]; goal];
    let mut queue = Capture {
        fifo: VecDeque::with_capacity(CAP),
        next: None,
        primed: false,
    };
    let mut offset = n;
    sink.GetBuffer(goal as u32)?;
    sink.ReleaseBuffer(goal as u32, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
    out.0.Start()?;
    if !e.online() {
        return Ok(());
    }
    let waits = [e.quit.0, tick.0, capture.0];
    let waits = &waits[..if input.is_some() { 3 } else { 2 }];
    let mut watchdog = Watchdog::new();
    loop {
        let wake = watchdog.wait(waits)?;
        if wake == Wake::Quit {
            return Ok(());
        }
        if let Some((_, src)) = &input {
            queue.drain(src, n, &stats, false)?;
        }
        if wake == Wake::Capture {
            continue;
        }
        let pad = out.0.GetCurrentPadding()? as usize;
        if adaptive {
            if stats.events.load(Relaxed) < 24 {
                if pad < 2 * period {
                    stats.extra.store(period as u32, Relaxed);
                }
            } else {
                if pad == 0 {
                    stats.extra.store(period as u32, Relaxed);
                }
                goal = stats.target(n);
            }
        }
        if pad >= goal {
            // Ticks alone are not progress if the endpoint consumes nothing.
            watchdog.check()?;
            continue;
        }
        let count = goal - pad;
        queue.fill(e, &mut offset, &mut staging[..count]);
        let pad = out.0.GetCurrentPadding()?;
        if pad == 0 {
            stats.empty.fetch_add(1, Relaxed);
            if adaptive {
                stats.extra.store(period as u32, Relaxed);
                goal = 3 * period;
            }
        }
        stats.minimum.fetch_min(pad, Relaxed);
        stats.events.fetch_add(1, Relaxed);
        let bytes = sink.GetBuffer(count as u32)?;
        std::ptr::copy_nonoverlapping(staging.as_ptr().cast::<u8>(), bytes, count * 8);
        sink.ReleaseBuffer(count as u32, 0)?;
        watchdog.progress();
    }
}
#[test]
fn discovery() {
    let ids = ["{ABCD}".to_string()];
    assert!(matches_device(&ids, "{abcd}"));
    assert!(!matches_device(&ids, "USB Audio CODEC"));
    assert!(!matches_device(&ids, "{other}"));
}
#[test]
#[ignore = "enumerates local endpoints without starting audio"]
fn enumerate_card() {
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
        {
            let d: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).unwrap();
            for flow in [eRender, eCapture] {
                endpoint(&d, flow, &containers()).unwrap();
            }
        }
        CoUninitialize();
    }
}

#[test]
fn capture_primes_recovers_and_counts_once() {
    use crate::{asio::Callbacks, engine::Buffers};
    use std::sync::Arc;
    for n in [128, 256, 512, 1024, 2048] {
        let mut b = Buffers::new(n, Callbacks::default());
        b.used[2] = true;
        let event = || Arc::new(Event::new(true).unwrap());
        let mut e = Engine::new(Arc::new(b), Arc::default(), event(), event());
        let mut q = Capture {
            fifo: VecDeque::from(vec![[0.5, -0.5]; reserve(n) + n - 1]),
            primed: false,
            next: None,
        };
        q.mix(&mut e);
        assert!(!q.primed);
        assert_eq!(q.fifo.len(), reserve(n) + n - 1);
        q.fifo.push_back([0.; 2]);
        q.mix(&mut e);
        assert!(q.primed);
        assert_eq!(q.fifo.len(), reserve(n));
        unsafe {
            assert_eq!(*e.buffers.plane(2, 1), 0.5);
            assert_eq!(*e.buffers.plane(3, 1), -0.5);
        }
        q.fifo.clear();
        q.mix(&mut e);
        q.mix(&mut e);
        assert!(!q.primed);
        unsafe {
            assert_eq!(*e.buffers.plane(2, 1), 0.);
        }
        assert_eq!(e.stats.shortages.load(Relaxed), 1);
        assert_eq!(e.stats.gaps.load(Relaxed), 1);
        q.fifo.resize(n + reserve(n), [0.25; 2]);
        q.mix(&mut e);
        assert!(q.primed);
    }
}

#[test]
fn respects_engine_constraints() {
    assert_eq!(short_period(48, 48, 480), Some(144));
    assert_eq!(short_period(192, 96, 480), Some(192));
    assert_eq!(short_period(480, 48, 480), None);
    assert_eq!(short_period(48, 0, 480), None);
    assert_eq!(short_period(128, 128, 192), None);
}

#[test]
fn capture_does_not_hide_stalled_render() {
    let [quit, tick, capture] = [true, false, false].map(|manual| Event::new(manual).unwrap());
    let waits = [quit.0, tick.0, capture.0];
    let done = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !done.load(Relaxed) {
                capture.signal();
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        let start = Instant::now();
        let watchdog = Watchdog::new();
        let mut packets = 0;
        let result = loop {
            match watchdog.wait(&waits) {
                Ok(Wake::Capture) if start.elapsed() < 2 * STALL => packets += 1,
                other => break other,
            }
        };
        let elapsed = start.elapsed();
        // Stop stays immediate while capture keeps signalling.
        quit.signal();
        let stop = Instant::now();
        let stopped = Watchdog::new().wait(&waits);
        let stop = stop.elapsed();
        done.store(true, Relaxed);
        assert!(result.is_err());
        assert!(packets > 50);
        assert!(elapsed >= STALL && elapsed < STALL + Duration::from_millis(500));
        assert_eq!(stopped.unwrap(), Wake::Quit);
        assert!(stop < Duration::from_millis(500));
    });
}

#[test]
fn render_progress_extends_deadline() {
    let [quit, tick, capture] = [true, false, false].map(|manual| Event::new(manual).unwrap());
    let waits = [quit.0, tick.0, capture.0];
    let expired = Instant::now().checked_sub(STALL).unwrap();
    let mut watchdog = Watchdog(expired);
    assert!(watchdog.check().is_err());
    assert!(watchdog.wait(&waits).is_err());
    // A pending tick gets a chance to render even after the deadline.
    tick.signal();
    capture.signal();
    assert_eq!(watchdog.wait(&waits).unwrap(), Wake::Render);
    watchdog.progress();
    assert!(watchdog.check().is_ok());
    assert_eq!(watchdog.wait(&waits).unwrap(), Wake::Capture);
}

#[test]
fn packets_cross_asio_block_boundaries() {
    use crate::asio::Callbacks;
    use std::sync::Arc;
    for n in [128, 256] {
        let mut b = Buffers::new(n, Callbacks::default());
        b.used[2] = true;
        let ev = || Arc::new(Event::new(true).unwrap());
        let mut e = Engine::new(Arc::new(b), Arc::default(), ev(), ev());
        e.stats.capture_period.store(144, Relaxed);
        let mut q = Capture {
            fifo: VecDeque::with_capacity(CAP),
            next: None,
            primed: false,
        };
        let mut offset = n;
        let mut packet = [[0.; 2]; 144];
        for i in 1..=1000 {
            q.fifo.extend([[0.5, -0.5]; 144]);
            q.fill(&mut e, &mut offset, &mut packet);
            assert_eq!(
                e.stats.frames.load(Relaxed) as usize,
                (i * 144usize).div_ceil(n) * n
            );
            assert!(q.fifo.len() < 1024);
        }
        assert!(q.primed);
        assert_eq!(e.stats.gaps.load(Relaxed), 0);
    }
}
