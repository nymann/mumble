use std::ffi::c_void;
use std::ptr;

use anyhow::Result;

use crate::ports::FocusedTextReader;

/// Reads the focused text element via the macOS Accessibility (AX) API.
///
/// Shares the Accessibility TCC grant that enigo already requires, so
/// no extra setup is needed. AX is best-effort: native Cocoa text
/// fields expose `AXValue`, but many web inputs, Electron apps, and
/// custom-drawn fields don't, in which case we return `Ok(None)`.
pub struct AxFocusedTextReader;

impl AxFocusedTextReader {
    pub fn new() -> Self {
        Self
    }
}

impl FocusedTextReader for AxFocusedTextReader {
    fn read(&self) -> Result<Option<String>> {
        unsafe {
            let system_wide = AXUIElementCreateSystemWide();
            if system_wide.is_null() {
                return Ok(None);
            }
            let focused_key = cfstr("AXFocusedUIElement");
            let value_key = cfstr("AXValue");
            // Drop CFStrings even on early return.
            let _focused_key_guard = CfReleaseGuard(focused_key);
            let _value_key_guard = CfReleaseGuard(value_key);
            let _sys_guard = CfReleaseGuard(system_wide);

            let mut focused: CFTypeRef = ptr::null();
            let err = AXUIElementCopyAttributeValue(system_wide, focused_key, &mut focused);
            if err != 0 || focused.is_null() {
                return Ok(None);
            }
            let _focused_guard = CfReleaseGuard(focused);

            let mut value: CFTypeRef = ptr::null();
            let err = AXUIElementCopyAttributeValue(focused, value_key, &mut value);
            if err != 0 || value.is_null() {
                return Ok(None);
            }
            let _value_guard = CfReleaseGuard(value);

            // Only accept strings — AXValue can also be e.g. a number on
            // sliders or an AXValueRef on geometry attributes.
            if CFGetTypeID(value) != CFStringGetTypeID() {
                return Ok(None);
            }
            Ok(cf_string_to_rust(value))
        }
    }
}

// ---------------------------------------------------------------------------
// Minimal CF / AX FFI. We intentionally avoid pulling in the
// `core-foundation` crate just to read one attribute.
// ---------------------------------------------------------------------------

#[allow(non_camel_case_types)]
type CFTypeRef = *const c_void;
#[allow(non_camel_case_types)]
type CFStringRef = *const c_void;
#[allow(non_camel_case_types)]
type AXUIElementRef = *const c_void;
#[allow(non_camel_case_types)]
type CFAllocatorRef = *const c_void;
#[allow(non_camel_case_types)]
type CFTypeID = usize;
#[allow(non_camel_case_types)]
type CFIndex = isize;
#[allow(non_camel_case_types)]
type Boolean = u8;

// kCFStringEncodingUTF8
const UTF8: u32 = 0x0800_0100;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: CFTypeRef);
    fn CFGetTypeID(cf: CFTypeRef) -> CFTypeID;
    fn CFStringGetTypeID() -> CFTypeID;
    fn CFStringCreateWithBytes(
        alloc: CFAllocatorRef,
        bytes: *const u8,
        num_bytes: CFIndex,
        encoding: u32,
        is_external_representation: Boolean,
    ) -> CFStringRef;
    fn CFStringGetLength(s: CFStringRef) -> CFIndex;
    fn CFStringGetMaximumSizeForEncoding(length: CFIndex, encoding: u32) -> CFIndex;
    fn CFStringGetCString(
        s: CFStringRef,
        buffer: *mut u8,
        buffer_size: CFIndex,
        encoding: u32,
    ) -> Boolean;
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXUIElementCreateSystemWide() -> AXUIElementRef;
    fn AXUIElementCopyAttributeValue(
        element: AXUIElementRef,
        attribute: CFStringRef,
        value: *mut CFTypeRef,
    ) -> i32;
}

struct CfReleaseGuard(CFTypeRef);
impl Drop for CfReleaseGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) };
        }
    }
}

unsafe fn cfstr(s: &str) -> CFStringRef {
    unsafe {
        CFStringCreateWithBytes(
            ptr::null(),
            s.as_ptr(),
            s.len() as CFIndex,
            UTF8,
            0,
        )
    }
}

unsafe fn cf_string_to_rust(s: CFStringRef) -> Option<String> {
    unsafe {
        let len = CFStringGetLength(s);
        let cap = CFStringGetMaximumSizeForEncoding(len, UTF8) + 1;
        if cap <= 0 {
            return Some(String::new());
        }
        let mut buf = vec![0u8; cap as usize];
        if CFStringGetCString(s, buf.as_mut_ptr(), cap, UTF8) == 0 {
            return None;
        }
        let nul = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        buf.truncate(nul);
        String::from_utf8(buf).ok()
    }
}
