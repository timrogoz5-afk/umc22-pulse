use super::*;
use std::cell::Cell;

thread_local! {static ROUTE:Cell<(*const Buffers,usize)>=const {Cell::new((std::ptr::null(),0))};}
fn sample(frame: usize) -> i32 {
    (frame as i32 % 4096 - 2048) * 65536
}
unsafe extern "system" fn loopback(half: i32, _: i32) {
    let (ptr, base) = ROUTE.get();
    let b = &*ptr;
    for k in 0..2 {
        let src = b.plane(2 + k, half as usize);
        let dst = b.plane(k, half as usize);
        for j in 0..b.n {
            let x = sample(base + j) as f32 / 2147483648.;
            assert_eq!(*src.add(j), if k == 0 { x } else { -x });
            *dst.add(j) = *src.add(j);
        }
    }
    ROUTE.set((ptr, base + b.n));
}
/// Advance the USB clock during a simulated late host callback. Compare
/// all four channels across FIFO wraparound without opening a device.
pub fn check_queues() {
    for bypass in [false, true] {
        for n in [128, 256, 512, 1024, 2048] {
            for packet in [48, 96, 192, n] {
                let mut buffers = Buffers::new(
                    n,
                    Callbacks {
                        swap: Some(loopback),
                        ..Default::default()
                    },
                );
                buffers.used = [true; 4];
                let event = || Arc::new(Event::new(true).unwrap());
                let mut e = Engine::new(
                    Arc::new(buffers),
                    Stats::configured(48000, bypass),
                    event(),
                    event(),
                );
                ROUTE.set((Arc::as_ptr(&e.buffers), 0));
                let mut io: [Vec<i32>; 4] = std::array::from_fn(|_| vec![0; packet]);
                let mut hw = stereo();
                for (desc, plane) in hw.iter_mut().zip(&mut io) {
                    desc.data = [plane.as_mut_ptr().cast(); 2];
                }
                let bridge = Bridge::new(&e, packet, &hw).unwrap();
                bridge.streaming.store(true, Release);
                let delay =
                    n + packet + if n >= 512 { 2 * n } else { n.max(192) } + e.stats.delay();
                let mut tick = |clock: &mut usize| {
                    let [_, _, left, right] = &mut io;
                    for (j, (l, r)) in left.iter_mut().zip(right).enumerate() {
                        *l = sample(*clock + j);
                        *r = -*l;
                    }
                    unsafe {
                        bridge.transfer(0);
                    }
                    for (j, (&l, &r)) in io[0].iter().zip(&io[1]).enumerate() {
                        let expected = (*clock + j).checked_sub(delay).map_or(0, sample);
                        assert_eq!([l, r], [expected, -expected]);
                    }
                    *clock += packet;
                };
                let (mut clock, mut worker) = (0, 0);
                for block in 0..256 {
                    while bridge.input.len() < n {
                        tick(&mut clock);
                    }
                    bridge
                        .mix_with(&mut e, || {
                            let work = if n >= 512 && block % 8 == 2 { 7 } else { 3 };
                            worker = worker.max(clock) + n * work / 4;
                            while clock + packet <= worker {
                                tick(&mut clock);
                            }
                        })
                        .unwrap();
                }
                ROUTE.set((std::ptr::null(), 0));
                assert_eq!(e.stats.empty.load(Relaxed), 0);
                assert_eq!(e.stats.gaps.load(Relaxed), 0);
                println!("Queue PASS block {n}, packet {packet}, bypass {bypass}");
            }
        }
    }
}
#[test]
fn simulated_usb() {
    check_queues()
}

#[test]
fn repeated_underrun_drops_expired_frames() {
    unsafe extern "system" fn impulse(half: i32, _: i32) {
        let (ptr, index) = ROUTE.get();
        if index % 6 == 3 {
            *(*ptr).plane(0, half as usize) = 0.5;
        }
        ROUTE.set((ptr, index + 1));
    }
    let mut b = Buffers::new(
        128,
        Callbacks {
            swap: Some(impulse),
            ..Default::default()
        },
    );
    b.used[2] = true;
    let event = || Arc::new(Event::new(true).unwrap());
    let mut e = Engine::new(
        Arc::new(b),
        Stats::configured(48000, true),
        event(),
        event(),
    );
    let mut io = [[0i32; 48]; 4];
    let mut hw = stereo();
    for (desc, plane) in hw.iter_mut().zip(&mut io) {
        desc.data = [plane.as_mut_ptr().cast(); 2]
    }
    let bridge = Bridge::new(&e, 48, &hw).unwrap();
    bridge.streaming.store(true, Release);
    ROUTE.set((Arc::as_ptr(&e.buffers), 0));
    for cycle in 1..=4 {
        for _ in 0..8 {
            unsafe { bridge.transfer(0) }
        }
        assert_eq!(bridge.stats.empty.load(Relaxed), cycle);
        for _ in 0..3 {
            bridge.mix(&mut e).unwrap()
        }
        assert_eq!(bridge.output.available(), 368);
        for i in 0..8 {
            unsafe { bridge.transfer(0) }
            for (j, &sample) in io[0].iter().enumerate() {
                assert_eq!(sample, if i * 48 + j == 368 { 1 << 30 } else { 0 })
            }
            if bridge.input.len() >= 128 {
                bridge.mix(&mut e).unwrap()
            }
        }
        assert_eq!(bridge.output.available(), 368);
        assert_eq!(bridge.stats.empty.load(Relaxed), cycle);
    }
    ROUTE.set((std::ptr::null(), 0));
}
