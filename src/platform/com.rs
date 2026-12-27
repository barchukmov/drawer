use std::ffi::c_void;
use std::ptr::{null, null_mut};
use windows_sys::core::GUID;

/// Initializes COM (apartment-threaded) on this thread for its lifetime.
pub(crate) struct ComApartment(bool);

impl ComApartment {
    pub(crate) fn enter() -> Self {
        use windows_sys::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
        ComApartment(unsafe { CoInitializeEx(null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32) } >= 0)
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.0 {
            unsafe { windows_sys::Win32::System::Com::CoUninitialize() };
        }
    }
}

/// Owned COM interface pointer; Release on drop.
pub(crate) struct Com(pub(crate) *mut c_void);

impl Drop for Com {
    fn drop(&mut self) {
        unsafe {
            let f: extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(self.slot(2));
            f(self.0);
        }
    }
}

impl Com {
    pub(crate) fn new(p: *mut c_void) -> Option<Com> {
        if p.is_null() { None } else { Some(Com(p)) }
    }

    pub(crate) unsafe fn slot(&self, idx: usize) -> *const c_void {
        let vtbl = *(self.0 as *const *const *const c_void);
        *vtbl.add(idx)
    }

    pub(crate) fn qi(&self, iid: &GUID) -> Option<Com> {
        unsafe {
            let f: extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> i32 = std::mem::transmute(self.slot(0));
            let mut out = null_mut();
            if f(self.0, iid, &mut out) < 0 {
                return None;
            }
            Com::new(out)
        }
    }
}
