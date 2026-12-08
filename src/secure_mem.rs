use zeroize::Zeroize;
use windows::Win32::System::ErrorReporting::{
    WerRegisterExcludedMemoryBlock, WerUnregisterExcludedMemoryBlock,
};
use windows::Win32::System::Memory::{VirtualLock, VirtualUnlock};

/// Heap buffer that is pinned in the working set and excluded from Windows
/// Error Reporting dumps. Contents are zeroized before the pages are released.
pub struct LockedBytes {
    buf: Box<[u8]>,
    locked: bool,
    excluded: bool,
}

impl LockedBytes {
    pub fn zeroed(len: usize) -> Self {
        let buf = vec![0u8; len].into_boxed_slice();
        let ptr = buf.as_ptr() as *const core::ffi::c_void;
        let locked = !buf.is_empty() && unsafe { VirtualLock(ptr, len).is_ok() };
        let excluded =
            !buf.is_empty() && unsafe { WerRegisterExcludedMemoryBlock(ptr, len as u32).is_ok() };
        Self {
            buf,
            locked,
            excluded,
        }
    }

    pub fn from_slice(bytes: &[u8]) -> Self {
        let mut out = Self::zeroed(bytes.len());
        out.buf.copy_from_slice(bytes);
        out
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.buf
    }
}

impl Drop for LockedBytes {
    fn drop(&mut self) {
        self.buf.zeroize();
        let ptr = self.buf.as_ptr() as *const core::ffi::c_void;
        if self.excluded {
            unsafe {
                let _ = WerUnregisterExcludedMemoryBlock(ptr);
            }
        }
        if self.locked {
            unsafe {
                let _ = VirtualUnlock(ptr, self.buf.len());
            }
        }
    }
}
