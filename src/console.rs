//! Windows console: lets the classic conhost interpret escape codes (colors).

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetStdHandle(n: u32) -> *mut core::ffi::c_void;
    fn GetConsoleMode(h: *mut core::ffi::c_void, mode: *mut u32) -> i32;
    fn SetConsoleMode(h: *mut core::ffi::c_void, mode: u32) -> i32;
}

/// Switches virtual terminal processing on for stdout (or stderr); false
/// where it can't be, which then gets plain text.
pub fn enable_vt(stderr: bool) -> bool {
    const ENABLE_VIRTUAL_TERMINAL_PROCESSING: u32 = 0x0004;
    unsafe {
        let which = if stderr { -12i32 } else { -11i32 }; // STD_ERROR_HANDLE / STD_OUTPUT_HANDLE
        let h = GetStdHandle(which as u32);
        if h.is_null() || h == -1isize as *mut core::ffi::c_void {
            return false;
        }
        let mut mode = 0u32;
        if GetConsoleMode(h, &mut mode) == 0 {
            return false;
        }
        if mode & ENABLE_VIRTUAL_TERMINAL_PROCESSING != 0 {
            return true;
        }
        SetConsoleMode(h, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING) != 0
    }
}
