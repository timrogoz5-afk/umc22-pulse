use std::{os::windows::ffi::OsStrExt, path::PathBuf, ptr::null_mut};
use umc22pulse::asio::*;
use windows::core::GUID;
use windows_sys::Win32::{Foundation::FreeLibrary, System::LibraryLoader::*};
type Entry = unsafe extern "system" fn(*const GUID, *const GUID, *mut Ptr) -> i32;

pub struct Host {
    module: Ptr,
    pub p: Ptr,
    pub api: &'static Asio,
}
impl Host {
    pub unsafe fn load(installed: bool) -> Self {
        let dir = if installed {
            PathBuf::from(std::env::var_os("ProgramFiles").unwrap()).join("UMC22 Pulse")
        } else {
            std::env::current_exe()
                .unwrap()
                .parent()
                .unwrap()
                .to_owned()
        };
        let path = dir.join("UMC22Pulse.dll");
        let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
        let module = LoadLibraryW(wide.as_ptr());
        assert!(!module.is_null(), "Cannot open {}", path.display());
        let entry: Entry = std::mem::transmute(
            GetProcAddress(module, c"DllGetClassObject".as_ptr().cast())
                .expect("DllGetClassObject"),
        );
        let mut f = null_mut();
        assert_eq!(entry(&ID, &FACTORY, &mut f), 0);
        let factory = &**f.cast::<*const Factory>();
        let mut p = null_mut();
        assert_eq!((factory.create)(f, null_mut(), &ID, &mut p), 0);
        (factory.release)(f);
        let api = &**p.cast::<*const Asio>();
        assert_ne!((api.init)(p, null_mut()), 0);
        Self { module, p, api }
    }
    pub unsafe fn size(&self) -> i32 {
        let (mut a, mut b, mut n, mut step) = (0, 0, 0, 1);
        assert_eq!(
            (self.api.sizes)(self.p, &mut a, &mut b, &mut n, &mut step),
            0
        );
        assert_eq!((a, b, step), (128, 2048, -1));
        n
    }
    pub unsafe fn channels(&self) -> (i32, i32) {
        let (mut a, mut b) = (0, 0);
        assert_eq!((self.api.channels)(self.p, &mut a, &mut b), 0);
        (a, b)
    }
}
impl Drop for Host {
    fn drop(&mut self) {
        unsafe {
            (self.api.dispose)(self.p);
            (self.api.release)(self.p);
            FreeLibrary(self.module);
        }
    }
}
