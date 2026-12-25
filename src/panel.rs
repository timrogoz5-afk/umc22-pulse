use crate::{engine::PENDING, Object, FAILED};
use std::{ptr::null_mut, sync::atomic::Ordering::Relaxed};
use windows_sys::{
    w,
    Win32::{
        Foundation::*,
        Graphics::{Dwm::*, Gdi::*},
        System::{LibraryLoader::*, Registry::*},
        UI::{
            Controls::*, HiDpi::*, Input::KeyboardAndMouse::GetActiveWindow, WindowsAndMessaging::*,
        },
    },
};
const KEY: *const u16 = w!("Software\\UMC22 Pulse");
const VALUE: *const u16 = w!("Profile");
pub fn card() -> String {
    let mut value = [0u16; 64];
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            KEY,
            w!("ContainerId"),
            RRF_RT_REG_SZ,
            null_mut(),
            value.as_mut_ptr().cast(),
            &mut 128,
        )
    };
    match rc {
        0 => String::from_utf16_lossy(
            &value[..value.iter().position(|v| *v == 0).unwrap_or(value.len())],
        ),
        ERROR_FILE_NOT_FOUND => String::new(),
        _ => "Invalid selection".into(),
    }
}
pub fn mode() -> u32 {
    let mode = windows_audio();
    if mode == 0 && !card().is_empty() {
        1
    } else {
        mode
    }
}
unsafe fn populate(h: HWND) {
    let saved = card();
    let mut ids = crate::wasapi::cards();
    if !saved.is_empty() && !ids.iter().any(|id| id.eq_ignore_ascii_case(&saved)) {
        text(h, 218, "Saved card unavailable. Reconnect or select again.");
        ids.push(saved.clone());
    } else {
        text(h,218,"Selecting a card forces WASAPI. Automatic requires one matching card for Windows audio.");
    }
    ids.insert(0, "Automatic".into());
    let combo = GetDlgItem(h, 217);
    SendMessageW(combo, CB_SETDROPPEDWIDTH, 400, 0);
    for (i, id) in ids.iter().enumerate() {
        let label: Vec<_> = id.encode_utf16().chain([0]).collect();
        SendMessageW(combo, CB_ADDSTRING, 0, label.as_ptr() as isize);
        if i == 0 || id.eq_ignore_ascii_case(&saved) {
            SendMessageW(combo, CB_SETCURSEL, i, 0);
        }
    }
}
unsafe fn save_card(h: HWND) -> bool {
    let combo = GetDlgItem(h, 217);
    let row = SendMessageW(combo, CB_GETCURSEL, 0, 0);
    if row < 0 {
        return false;
    }
    let mut id = [0u16; 64];
    if row > 0 {
        let len = SendMessageW(combo, CB_GETLBTEXTLEN, row as usize, 0);
        if !(1..64).contains(&len)
            || SendMessageW(combo, CB_GETLBTEXT, row as usize, id.as_mut_ptr() as isize) != len
        {
            return false;
        }
    }
    let size = id.iter().position(|v| *v == 0).unwrap() + 1;
    RegSetKeyValueW(
        HKEY_CURRENT_USER,
        KEY,
        w!("ContainerId"),
        REG_SZ,
        id.as_ptr().cast(),
        size as u32 * 2,
    ) == 0
}
fn windows_audio() -> u32 {
    let mut value = 0u32;
    unsafe {
        if RegGetValueW(
            HKEY_CURRENT_USER,
            KEY,
            w!("WindowsAudio"),
            RRF_RT_REG_DWORD,
            null_mut(),
            (&mut value as *mut u32).cast(),
            &mut 4,
        ) == 0
            && value <= 2
        {
            value
        } else {
            0
        }
    }
}
pub fn profile() -> u32 {
    let mut value = 0u32;
    let ok = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            KEY,
            VALUE,
            RRF_RT_REG_DWORD,
            null_mut(),
            (&mut value as *mut u32).cast(),
            &mut 4,
        )
    };
    if ok != 0 || value & 7 > 4 {
        10
    } else {
        value & 31
    }
}
unsafe fn selected(h: HWND) -> u32 {
    let i = (201..=205)
        .find(|&i| IsDlgButtonChecked(h, i) != 0)
        .unwrap_or(203);
    (i - 201) as u32
        + 16 * IsDlgButtonChecked(h, 216)
        + if IsDlgButtonChecked(h, 209) != 0 {
            8
        } else {
            0
        }
}
unsafe fn text(h: HWND, id: i32, s: &str) {
    let mut current = [0; 160];
    let len = GetDlgItemTextW(h, id, current.as_mut_ptr(), 160) as usize;
    if current[..len].iter().copied().eq(s.encode_utf16()) {
        return;
    }
    let buf: Vec<_> = s.encode_utf16().chain([0]).collect();
    SetDlgItemTextW(h, id, buf.as_ptr());
}
unsafe fn update(h: HWND, d: &Object) {
    let s = d.state.lock().unwrap();
    let scale = s.hz as f64 / 1000.;
    text(h, 215, &format!("{} Hz", s.hz));
    if s.buffers.is_none() {
        drop(s);
        text(h, 206, "Offline   /   Next session");
        text(
            h,
            207,
            &format!(
                "Buffer duration   {:.2} ms",
                (128 << (selected(h) & 7)) as f64 / scale
            ),
        );
        text(
            h,
            208,
            "For live changes, use Show ASIO panel in FL Studio.",
        );
        text(h, 214, "");
        text(h, 219, "");
        return;
    }
    let t = s.stats.clone();
    let mode = match t.status.load(Relaxed) {
        PENDING => "Starting",
        x if x < 0 => "Error",
        _ if s.worker.is_none() => "Stopped",
        _ if t.exclusive.load(Relaxed) => "WASAPI exclusive",
        _ if t.direct_out.load(Relaxed) > 0 => "BEHRINGER ASIO",
        _ => "WASAPI shared",
    };
    let n = s.size();
    let (a, b) = s.latency();
    drop(s);
    text(h, 206, &format!("{mode} / {n} samples"));
    let input = if a > 0 {
        format!("In {:.2} ms    ", a as f64 / scale)
    } else {
        String::new()
    };
    text(h, 207, &format!("{input}Out {:.2} ms", b as f64 / scale));
    let empty = if t.exclusive.load(Relaxed) {
        "n/a".to_string()
    } else {
        t.empty.load(Relaxed).to_string()
    };
    text(
        h,
        208,
        &format!(
            "Empty: {empty}   Gaps: {}   Slow blocks: {}",
            t.gaps.load(Relaxed),
            t.slow.load(Relaxed)
        ),
    );
    let mut diag = crate::asio::diagnostic(std::array::from_fn(|i| {
        t.native_error[i].load(std::sync::atomic::Ordering::Acquire)
    }));
    if t.status.load(Relaxed) as u32 == 0x80070490 {
        diag.push_str(" Select matching WASAPI endpoints.");
    }
    text(h, 219, &diag);
    text(h, 214, &format!("I/O errors: {}", t.errors.load(Relaxed)));
}
const BG: u32 = 0x252525;
unsafe fn brush(dc: HDC, color: u32) -> HBRUSH {
    SetDCBrushColor(dc, color);
    GetStockObject(DC_BRUSH)
}
unsafe fn paint(h: HWND, dc: HDC) {
    let saved = SaveDC(dc);
    let mut r = std::mem::zeroed();
    GetClientRect(h, &mut r);
    let state = SendMessageW(h, BM_GETSTATE, 0, 0);
    let checked = state & 1 != 0;
    let checkbox = matches!(GetDlgCtrlID(h), 209 | 216);
    let mut label = [0; 64];
    let len = GetWindowTextW(h, label.as_mut_ptr(), 64);
    SelectObject(dc, SendMessageW(h, WM_GETFONT, 0, 0) as _);
    SetBkMode(dc, TRANSPARENT as i32);
    SetTextColor(dc, 0xe5e5e5);
    let face = if state & 4 != 0 {
        0x4e402a
    } else if checked {
        0x625034
    } else {
        0x333333
    };
    let edge = if checked { 0xc9ad80 } else { 0x575757 };
    let mut box_rect = r;
    if checkbox {
        FillRect(dc, &r, brush(dc, BG));
        let side = r.bottom * 7 / 10;
        let y = (r.bottom - side) / 2;
        box_rect = RECT {
            left: 0,
            top: y,
            right: side,
            bottom: y + side,
        };
        r.left = side + side / 2;
    }
    FillRect(dc, &box_rect, brush(dc, face));
    FrameRect(dc, &box_rect, brush(dc, edge));
    if checkbox && checked {
        let side = box_rect.right;
        let y = box_rect.top;
        let pen = CreatePen(PS_SOLID, (side * 2 / 13).max(1), 0xfaedd7);
        let old = SelectObject(dc, pen);
        let pts = [
            POINT {
                x: side / 5,
                y: y + side / 2,
            },
            POINT {
                x: side * 2 / 5,
                y: y + side * 7 / 10,
            },
            POINT {
                x: side * 4 / 5,
                y: y + side * 3 / 10,
            },
        ];
        Polyline(dc, pts.as_ptr(), 3);
        SelectObject(dc, old);
        DeleteObject(pen);
    }
    DrawTextW(
        dc,
        label.as_ptr(),
        len,
        &mut r,
        DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | if checkbox { DT_LEFT } else { DT_CENTER },
    );
    if state & 8 != 0 && SendMessageW(h, WM_QUERYUISTATE, 0, 0) & 1 == 0 {
        InflateRect(&mut r, -2, -2);
        DrawFocusRect(dc, &r);
    }
    RestoreDC(dc, saved);
}
unsafe extern "system" fn button(h: HWND, m: u32, w: usize, l: isize) -> isize {
    match m {
        WM_ERASEBKGND => return 1,
        WM_PAINT => {
            let mut ps = std::mem::zeroed();
            let dc = BeginPaint(h, &mut ps);
            paint(h, dc);
            EndPaint(h, &ps);
            return 0;
        }
        WM_PRINTCLIENT => {
            paint(h, w as _);
            return 0;
        }
        _ => {}
    }
    let original: WNDPROC = std::mem::transmute(GetWindowLongPtrW(h, GWLP_USERDATA));
    let result = CallWindowProcW(original, h, m, w, l);
    if matches!(
        m,
        BM_SETCHECK | BM_SETSTATE | BM_SETSTYLE | WM_SETFOCUS | WM_KILLFOCUS | WM_UPDATEUISTATE
    ) {
        InvalidateRect(h, std::ptr::null(), 0);
    }
    result
}
unsafe extern "system" fn dialog(h: HWND, m: u32, w: usize, l: isize) -> isize {
    let d = (GetWindowLongPtrW(h, GWLP_USERDATA) as *const Object).as_ref();
    match m {
        WM_INITDIALOG => {
            SetWindowLongPtrW(h, GWLP_USERDATA, l);
            for (attr, v) in [(20, 1i32), (33, 3)] {
                DwmSetWindowAttribute(h, attr, (&v as *const i32).cast(), 4);
            }
            for id in [201, 202, 203, 204, 205, 209, 216, IDOK, IDCANCEL] {
                let b = GetDlgItem(h, id);
                let old = SetWindowLongPtrW(b, GWLP_WNDPROC, button as *const () as isize);
                SetWindowLongPtrW(b, GWLP_USERDATA, old);
            }
            let state = (*(l as *const Object)).state.lock().unwrap();
            let v = state.buffers.as_ref().map_or(state.preferred, |b| {
                (b.n / 128).trailing_zeros()
                    | (u32::from(state.inputs) * 8)
                    | (u32::from(state.stats.bypass) * 16)
            });
            drop(state);
            populate(h);
            CheckDlgButton(h, 216, ((v & 16) != 0).into());
            CheckRadioButton(h, 201, 205, 201 + (v & 7) as i32);
            CheckDlgButton(h, 209, (v & 8 != 0).into());
            update(h, &*(l as *const Object));
            SetTimer(h, 1, 250, None);
            1
        }
        WM_CTLCOLORDLG | WM_CTLCOLORSTATIC => {
            let dc = w as HDC;
            let id = GetDlgCtrlID(l as HWND);
            SetTextColor(
                dc,
                if matches!(id, 208 | 210..=214) {
                    0xbbbbbb
                } else {
                    0xdcdcdc
                },
            );
            SetBkColor(dc, BG);
            brush(dc, BG) as isize
        }
        WM_DRAWITEM => {
            let item = &*(l as *const DRAWITEMSTRUCT);
            let mut r = item.rcItem;
            r.bottom = r.top + 1;
            FillRect(item.hDC, &r, brush(item.hDC, 0x4c4c4c));
            1
        }
        WM_TIMER => {
            if let Some(d) = d {
                update(h, d);
            }
            1
        }
        WM_COMMAND => {
            match (w & 65535) as i32 {
                IDOK => {
                    let v = selected(h);
                    if v&16!=0 && profile()&16==0 && MessageBoxW(h,w!("Bypass removes peak protection. Lower output volume before continuing. Enable bypass?"),w!("UMC22 Pulse"),MB_YESNO|MB_ICONWARNING|MB_DEFBUTTON2)!=IDYES{return 1}
                    if RegSetKeyValueW(
                        HKEY_CURRENT_USER,
                        KEY,
                        VALUE,
                        REG_DWORD,
                        (&v as *const u32).cast(),
                        4,
                    ) != 0
                        || !save_card(h)
                    {
                        MessageBoxW(h, w!("Cannot save profile."), w!("UMC22 Pulse"), MB_OK);
                    } else {
                        EndDialog(h, 100 + v as isize);
                    }
                }
                IDCANCEL => {
                    EndDialog(h, 2);
                }
                _ => {
                    if let Some(d) = d {
                        update(h, d);
                    }
                }
            }
            1
        }
        WM_CLOSE => {
            EndDialog(h, 2);
            1
        }
        _ => 0,
    }
}
pub unsafe fn show(d: &Object) -> i32 {
    let mut module = null_mut();
    if GetModuleHandleExW(
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        dialog as *const u16,
        &mut module,
    ) == 0
    {
        return FAILED;
    }
    let old = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    let prior = card();
    let result = DialogBoxParamW(
        module,
        101 as *const u16,
        GetActiveWindow(),
        Some(dialog),
        d as *const _ as isize,
    );
    if !old.is_null() {
        SetThreadDpiAwarenessContext(old);
    }
    if (100..=131).contains(&result) && !d.apply(result as u32 - 100, prior != card()) {
        MessageBoxW(
            GetActiveWindow(),
            w!("Settings saved. Reopen this driver to apply."),
            w!("UMC22 Pulse 4.0"),
            MB_ICONINFORMATION,
        );
    }
    if result < 0 {
        FAILED
    } else {
        0
    }
}
