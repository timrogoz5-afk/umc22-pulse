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
const PAIR_ERROR: windows::core::HRESULT = windows::core::HRESULT(0x80070490u32 as i32);
fn selected_ids(mut ids: Vec<String>, selected: &str) -> Vec<String> {
    if !selected.is_empty() {
        ids.retain(|v| v.eq_ignore_ascii_case(selected));
    }
    ids
}
fn candidates() -> Vec<String> {
    selected_ids(containers(), &crate::panel::card())
}
pub fn cards() -> Vec<String> {
    std::thread::spawn(|| unsafe {
        if CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_err() {
            return vec![];
        }
        let result = active_cards().unwrap_or_default();
        CoUninitialize();
        result
    })
    .join()
    .unwrap_or_default()
}
unsafe fn active_cards() -> Result<Vec<String>> {
    let d: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let mut ids = containers();
    ids.retain(|id| endpoint(&d, eRender, std::slice::from_ref(id)).is_ok());
    ids.sort();
    ids.dedup();
    Ok(ids)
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
                return Err(PAIR_ERROR.into());
            }
            found = Some((device, id));
        }
    }
    found.ok_or(PAIR_ERROR.into())
}
unsafe fn pair(d: &IMMDeviceEnumerator, inputs: bool) -> Result<(IMMDevice, Option<IMMDevice>)> {
    let (render, id) = endpoint(d, eRender, &candidates())?;
    let input = if inputs {
        Some(endpoint(d, eCapture, &[id])?.0)
    } else {
        None
    };
    Ok((render, input))
}
pub unsafe fn supports(hz: u32, inputs: bool, routes: Routes) -> bool {
    let probe = || -> Result<bool> {
        let d: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let (out, mic) = pair(&d, inputs)?;
        let mut shared = routes.shared;
        let mut pcm = routes.exclusive;
        for dev in std::iter::once(out).chain(mic) {
            let c: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
            if pcm {
                pcm = c
                    .IsFormatSupported(AUDCLNT_SHAREMODE_EXCLUSIVE, &pcm_format(hz), None)
                    .0
                    == 0
            }
            if let Ok(fmt) = c.GetMixFormat() {
                shared &= compatible(fmt, hz);
                CoTaskMemFree(Some(fmt.cast()));
            } else {
                shared = false
            }
        }
        Ok(shared || pcm)
    };
    probe().unwrap_or(false)
}
fn short_period(min: u32, step: u32, max: u32, hz: u32) -> Option<u32> {
    let ceiling = hz / 100;
    if step == 0 || step > ceiling || min >= ceiling {
        return None;
    }
    let period = min.max((hz * 3).div_ceil(1000)).div_ceil(step) * step;
    (period < ceiling && period <= max).then_some(period)
}
unsafe fn compatible(fmt: *const WAVEFORMATEX, hz: u32) -> bool {
    let f = *fmt;
    let float = f.wFormatTag == 3
        || (f.wFormatTag == 0xfffe && f.cbSize >= 22 && {
            let sub = (*fmt.cast::<WAVEFORMATEXTENSIBLE>()).SubFormat;
            sub == GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71)
        });
    float
        && f.nChannels == 2
        && f.nSamplesPerSec == hz
        && f.wBitsPerSample == 32
        && f.nBlockAlign == 8
}
unsafe fn open(
    hz: u32,
    dev: IMMDevice,
    event: &Event,
    frames: usize,
    period: &std::sync::atomic::AtomicU32,
    low: bool,
) -> Result<IAudioClient> {
    let mut client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
    let fmt = client.GetMixFormat()?;
    let result = if compatible(fmt, hz) {
        // A shared endpoint may be locked to another period by a running app.
        // Retry with a fresh client and the normal shared buffer in that case.
        let fast = || -> Result<u32> {
            if !low {
                return Err(E_FAIL.into());
            }
            let c = client.cast::<IAudioClient3>()?;
            let (mut default, mut step, mut min, mut max) = (0, 0, 0, 0);
            c.GetSharedModeEnginePeriod(fmt, &mut default, &mut step, &mut min, &mut max)?;
            let p = short_period(min, step, max, hz).ok_or(E_FAIL)?;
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
                    frames as i64 * 10000000 / hz as i64,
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
fn pcm_format(hz: u32) -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: 1,
        nChannels: 2,
        nSamplesPerSec: hz,
        nAvgBytesPerSec: hz * 4,
        nBlockAlign: 4,
        wBitsPerSample: 16,
        cbSize: 0,
    }
}
unsafe fn pcm_stream(dev: IMMDevice, event: &Event, hz: u32) -> Result<(Stream, usize)> {
    let c: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
    let fmt = pcm_format(hz);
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

// IAudioClock gives device ticks and the corresponding QPC in 100 ns units.
// Convert the absolute frame count, never a sum of rounded block durations.
struct Timeline {
    clock: IAudioClock,
    freq: u64,
    submitted: u64,
}
impl Timeline {
    unsafe fn new(out: &Stream) -> Result<Self> {
        let clock: IAudioClock = out.0.GetService()?;
        let freq = clock.GetFrequency()?;
        if freq == 0 {
            return Err(E_FAIL.into());
        }
        Ok(Self {
            clock,
            freq,
            submitted: 0,
        })
    }
    unsafe fn anchor(&mut self, e: &mut Engine, count: usize) -> Result<()> {
        let (mut position, mut qpc) = (0, 0);
        self.clock.GetPosition(&mut position, Some(&mut qpc))?;
        if qpc == 0 {
            return Err(E_FAIL.into());
        }
        let hz = e.stats.rate() as u128;
        let elapsed = (position as u128 * 1_000_000_000 / self.freq as u128) as u64;
        let now = qpc * 100;
        let origin = now.saturating_sub(elapsed);
        // Reset the mapping when the endpoint has consumed more than a full refill.
        let latest = now
            .saturating_sub(((self.submitted + count as u64) as u128 * 1_000_000_000 / hz) as u64);
        e.clock_origin = Some(origin.max(latest));
        self.submitted += count as u64;
        Ok(())
    }
}
pub unsafe fn exclusive(e: &mut Engine) -> Result<()> {
    let d: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let (render, input) = pair(&d, true)?;
    let input = input.ok_or(PAIR_ERROR)?;
    let tick = Event::new(false).map_err(|_| E_FAIL)?;
    let capture = Event::new(false).map_err(|_| E_FAIL)?;
    let (out, packet) = pcm_stream(render, &tick, e.stats.rate())?;
    let (mic, chunk) = pcm_stream(input, &capture, e.stats.rate())?;
    let mut timeline = Timeline::new(&out)?;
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
        .store((2 * packet + stats.delay() + n / 2) as u32, Relaxed);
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
                timeline.anchor(e, packet)?;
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
    let (render, mic) = pair(&devices, e.buffers.recording())?;
    let out = Stream(open(
        stats.rate(),
        render,
        &tick,
        stats.target(n).max(stats.rate() as usize * 3 / 100),
        &stats.render_period,
        n < 512,
    )?);
    let mut timeline = Timeline::new(&out)?;
    let sink: IAudioRenderClient = out.0.GetService()?;
    let input = if e.buffers.recording() {
        let stream = Stream(open(
            stats.rate(),
            mic.ok_or(PAIR_ERROR)?,
            &capture,
            stats.rate() as usize / 10,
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
    // Fix the reserve for the entire session, including warm-up and xruns.
    let goal = capacity.min(stats.target(n));
    stats.goal.store(goal as u32, Relaxed);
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
        if pad >= goal {
            // Ticks alone are not progress if the endpoint consumes nothing.
            watchdog.check()?;
            continue;
        }
        let count = goal - pad;
        timeline.anchor(e, count)?;
        queue.fill(e, &mut offset, &mut staging[..count]);
        let pad = out.0.GetCurrentPadding()?;
        if pad == 0 {
            stats.empty.fetch_add(1, Relaxed);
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
            pair(&d, true).unwrap();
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
            fifo: VecDeque::from(vec![[0.5, -0.5]; reserve(n, 48000) + n - 1]),
            primed: false,
            next: None,
        };
        q.mix(&mut e);
        assert!(!q.primed);
        assert_eq!(q.fifo.len(), reserve(n, 48000) + n - 1);
        q.fifo.push_back([0.; 2]);
        q.mix(&mut e);
        assert!(q.primed);
        assert_eq!(q.fifo.len(), reserve(n, 48000));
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
        q.fifo.resize(n + reserve(n, 48000), [0.25; 2]);
        q.mix(&mut e);
        assert!(q.primed);
    }
}

#[test]
fn respects_engine_constraints() {
    assert_eq!(short_period(44, 1, 441, 44100), Some(133));
    assert_eq!(short_period(48, 48, 480, 48000), Some(144));
    assert_eq!(short_period(192, 96, 480, 48000), Some(192));
    assert_eq!(short_period(480, 48, 480, 48000), None);
    assert_eq!(short_period(48, 0, 480, 48000), None);
    assert_eq!(short_period(128, 128, 192, 48000), None);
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

#[test]
fn card_binding() {
    let ids = vec!["A".into(), "B".into()];
    assert_eq!(selected_ids(ids.clone(), ""), ids);
    let chosen = selected_ids(ids.clone(), "a");
    assert_eq!(chosen, ["A"]);
    assert!(!matches_device(&chosen, "B"));
    assert!(selected_ids(vec!["B".into()], "A").is_empty());
    assert!(selected_ids(ids, "other port").is_empty());
}

#[test]
fn batched_clock_and_fixed_goal() {
    use std::sync::Arc;
    let ev = || Arc::new(Event::new(true).unwrap());
    for hz in [44100, 48000] {
        let mut e = Engine::new(
            Arc::new(Buffers::new(128, Default::default())),
            Stats::configured(hz, true),
            ev(),
            ev(),
        );
        let mut q = Capture {
            fifo: VecDeque::new(),
            primed: false,
            next: None,
        };
        let mut offset = 128;
        let mut packet = [[0.; 2]; 480];
        let base = 1000000000;
        e.clock_origin = Some(base);
        for i in 1..=1000u64 {
            q.fill(&mut e, &mut offset, &mut packet);
            let (frame, ns) = e.stats.snapshot();
            assert_eq!(frame, (i * 480 - 1) / 128 * 128);
            assert_eq!(ns, base + frame * 1000000000 / hz as u64);
        }
    }
    let s = Stats::configured(48000, false);
    s.goal.store(s.target(128).min(1440) as u32, Relaxed);
    for event in 0..50 {
        s.events.store(event, Relaxed);
        if event == 30 {
            s.empty.fetch_add(1, Relaxed);
        }
        assert_eq!(s.latency(128, true).1, 1120);
    }
}
