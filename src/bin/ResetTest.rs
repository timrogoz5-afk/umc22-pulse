mod common;
use common::Host;
use std::{
    ptr::null_mut,
    sync::atomic::{AtomicI32, Ordering::Relaxed},
};
use umc22pulse::asio::*;
use windows_sys::{
    w,
    Win32::{
        Foundation::HWND,
        System::Registry::*,
        UI::{Controls::*, Input::KeyboardAndMouse::GetActiveWindow, WindowsAndMessaging::*},
    },
};
static ACTIVE: AtomicI32 = AtomicI32::new(-1);
static RESETS: AtomicI32 = AtomicI32::new(0);
static CHANGES: AtomicI32 = AtomicI32::new(0);
static WANTED: AtomicI32 = AtomicI32::new(0);
static ACCEPT: AtomicI32 = AtomicI32::new(1);
static BUTTON: AtomicI32 = AtomicI32::new(-1);
unsafe extern "system" fn swap(_: i32, _: i32) {}
unsafe extern "system" fn msg(code: i32, v: i32, _: Ptr, _: *mut f64) -> i32 {
    match code {
        3 => {
            RESETS.fetch_add(1, Relaxed);
            ACCEPT.load(Relaxed)
        }
        4 => {
            CHANGES.fetch_add(1, Relaxed);
            WANTED.store(v, Relaxed);
            1
        }
        _ => 0,
    }
}
unsafe extern "system" fn click(_: HWND, _: u32, timer: usize, _: u32) {
    let h = GetActiveWindow();
    if h.is_null() || GetDlgItem(h, 201).is_null() || GetDlgItem(h, 209).is_null() {
        return;
    }
    KillTimer(null_mut(), timer);
    ACTIVE.store(
        (201..=205)
            .find(|id| IsDlgButtonChecked(h, *id) != 0)
            .unwrap_or(200)
            - 201,
        Relaxed,
    );
    let v = BUTTON.load(Relaxed);
    if v >= 0 {
        CheckRadioButton(h, 201, 205, 201 + (v & 7));
        CheckDlgButton(h, 209, (v & 8 != 0).into());
    }
    PostMessageW(h, WM_COMMAND, if v < 0 { 2 } else { 1 }, 0);
}
unsafe fn apply(h: &Host, v: i32) {
    BUTTON.store(v, Relaxed);
    assert_ne!(SetTimer(null_mut(), 0, 30, Some(click)), 0);
    assert_eq!((h.api.panel)(h.p), 0);
}
unsafe fn test() {
    let h = Host::load(false);
    let p = h.p;
    assert_eq!((h.api.version)(p), 40);
    assert_eq!(h.size(), 512);
    assert_eq!(h.channels(), (2, 2));
    assert_ne!((h.api.start)(p), 0);
    assert_eq!((h.api.can_rate)(p, 96000.), -995);
    let mut buf = stereo();
    let cb = Callbacks {
        swap: Some(swap),
        msg: Some(msg),
        ..Default::default()
    };
    assert_ne!((h.api.create)(p, buf.as_mut_ptr(), 2, 129, &cb), 0);
    assert_eq!((h.api.create)(p, buf.as_mut_ptr(), 2, 128, &cb), 0);
    apply(&h, -1);
    assert_eq!(ACTIVE.load(Relaxed), 0);
    assert_eq!(h.size(), 512);
    assert_eq!((h.api.dispose)(p), 0);
    let mut create = || {
        assert_eq!((h.api.create)(p, buf.as_mut_ptr(), 2, h.size(), &cb), 0);
        assert_ne!((h.api.create)(p, buf.as_mut_ptr(), 2, h.size(), &cb), 0);
    };
    create();
    apply(&h, -1);
    apply(&h, 10);
    assert_eq!(RESETS.load(Relaxed), 0);
    for i in [1, 0, 4, 3, 2, 1] {
        let before = RESETS.load(Relaxed);
        apply(&h, i | 8);
        assert_eq!(RESETS.load(Relaxed), before + 1);
        assert_eq!(h.size(), 128 << i);
        assert_eq!((h.api.dispose)(p), 0);
        create();
        let (mut a, mut b) = (0, 0);
        assert_eq!((h.api.latency)(p, &mut a, &mut b), 0);
        assert_eq!(a, h.size() + 960 + if i >= 2 { h.size() } else { 0 });
    }
    ACCEPT.store(0, Relaxed);
    apply(&h, 10);
    assert_eq!(CHANGES.load(Relaxed), 1);
    assert_eq!(WANTED.load(Relaxed), 512);
    assert_eq!((h.api.dispose)(p), 0);
    create();
    ACCEPT.store(1, Relaxed);
    apply(&h, 2);
    assert_eq!(RESETS.load(Relaxed), 8);
    assert_eq!((h.api.dispose)(p), 0);
    assert_eq!(h.channels(), (0, 2));
    create();
    apply(&h, 9);
    assert_eq!(RESETS.load(Relaxed), 9);
    assert_eq!((h.api.dispose)(p), 0);
    assert_eq!(h.channels(), (2, 2));
    assert_eq!(h.size(), 256);
}
fn main() {
    unsafe {
        std::thread::spawn(|| {
            std::thread::sleep(std::time::Duration::from_secs(15));
            std::process::exit(33);
        });
        let name: Vec<u16> = format!("Software\\Pulse_Test_{}\0", std::process::id())
            .encode_utf16()
            .collect();
        let mut root = null_mut();
        let mut key = null_mut();
        let mut disposition = 0;
        assert_eq!(
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                name.as_ptr(),
                0,
                null_mut(),
                REG_OPTION_VOLATILE,
                KEY_ALL_ACCESS,
                null_mut(),
                &mut root,
                &mut disposition
            ),
            0
        );
        assert_eq!(disposition, REG_CREATED_NEW_KEY);
        assert_eq!(
            RegCreateKeyExW(
                root,
                w!("Software\\UMC22 Pulse"),
                0,
                null_mut(),
                REG_OPTION_VOLATILE,
                KEY_ALL_ACCESS,
                null_mut(),
                &mut key,
                null_mut()
            ),
            0
        );
        RegCloseKey(key);
        assert_eq!(RegOverridePredefKey(HKEY_CURRENT_USER, root), 0);
        test();
        RegOverridePredefKey(HKEY_CURRENT_USER, null_mut());
        RegCloseKey(root);
        assert_eq!(RegDeleteTreeW(HKEY_CURRENT_USER, name.as_ptr()), 0);
        println!("Panel, ASIO reset, fallback and channel tests PASS");
    }
}
