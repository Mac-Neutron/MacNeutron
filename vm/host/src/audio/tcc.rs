// Nonblocking macOS TCC microphone authorization and CoreAudio input device description helpers
// (ported from vm/host/audio_tcc.m and vm/host/audio_tcc.h).

use std::ffi::{c_char, c_void};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};

use block2::RcBlock;
use objc2::rc::autoreleasepool;
use objc2::runtime::{AnyObject, Bool};
use objc2::{class, msg_send};

pub const MN_MIC_AUTHORIZED: i32 = 0;
pub const MN_MIC_NOT_DETERMINED: i32 = 1;
pub const MN_MIC_DENIED: i32 = 2;

const AV_AUTHORIZATION_STATUS_NOT_DETERMINED: isize = 0;
const AV_AUTHORIZATION_STATUS_AUTHORIZED: isize = 3;

const K_AUDIO_OBJECT_UNKNOWN: u32 = 0;
const K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL: u32 = 0x676c_6f62; // 'glob'
const K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN: u32 = 0;
const K_AUDIO_OBJECT_PROPERTY_NAME: u32 = 0x6c6e_616d; // 'lnam'
const K_AUDIO_DEVICE_PROPERTY_DEVICE_UID: u32 = 0x7569_6420; // 'uid '
const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;

#[repr(C)]
struct AudioObjectPropertyAddress {
    m_selector: u32,
    m_scope: u32,
    m_element: u32,
}

type CFStringRef = *const c_void;

#[link(name = "AVFoundation", kind = "framework")]
extern "C" {
    static AVMediaTypeAudio: *const AnyObject;
}

#[link(name = "CoreAudio", kind = "framework")]
extern "C" {
    fn AudioObjectGetPropertyData(
        in_object_id: u32,
        in_address: *const AudioObjectPropertyAddress,
        in_qualifier_data_size: u32,
        in_qualifier_data: *const c_void,
        io_data_size: *mut u32,
        out_data: *mut c_void,
    ) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFStringGetCString(
        the_string: CFStringRef,
        buffer: *mut c_char,
        buffer_size: isize,
        encoding: u32,
    ) -> u8;
    fn CFRelease(cf: *const c_void);
}

static REQUESTED: AtomicBool = AtomicBool::new(false);

/// Nonblocking check of macOS microphone TCC authorization. When `NotDetermined`, asynchronously
/// requests access at most once per process without blocking and returns [`MN_MIC_NOT_DETERMINED`].
pub fn mic_auth_status() -> i32 {
    autoreleasepool(|_| {
        let cls = class!(AVCaptureDevice);
        // SAFETY: `AVCaptureDevice` is a standard AVFoundation class and `AVMediaTypeAudio` is an
        // exported constant `NSString *` from AVFoundation.
        let status: isize = unsafe {
            let media_type = AVMediaTypeAudio;
            msg_send![cls, authorizationStatusForMediaType: media_type]
        };
        match status {
            AV_AUTHORIZATION_STATUS_AUTHORIZED => MN_MIC_AUTHORIZED,
            AV_AUTHORIZATION_STATUS_NOT_DETERMINED => {
                if !REQUESTED.swap(true, Ordering::AcqRel) {
                    let handler = RcBlock::new(|_granted: Bool| {});
                    // SAFETY: `requestAccessForMediaType:completionHandler:` takes `AVMediaTypeAudio`
                    // and an Objective-C block `void (^)(BOOL)` which `RcBlock` satisfies.
                    unsafe {
                        let media_type = AVMediaTypeAudio;
                        let _: () = msg_send![
                            cls,
                            requestAccessForMediaType: media_type,
                            completionHandler: &*handler
                        ];
                    }
                }
                MN_MIC_NOT_DETERMINED
            }
            _ => MN_MIC_DENIED,
        }
    })
}

fn copy_cfstring_prop(device_id: u32, sel: u32) -> Option<String> {
    let mut str_ref: CFStringRef = ptr::null();
    let mut sz = std::mem::size_of::<CFStringRef>() as u32;
    let addr = AudioObjectPropertyAddress {
        m_selector: sel,
        m_scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
        m_element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
    };
    // SAFETY: `addr` is a valid `AudioObjectPropertyAddress` and `str_ref` points to a
    // `CFStringRef`-sized output slot. On success CoreAudio returns a +1 retained `CFStringRef`.
    let rc = unsafe {
        AudioObjectGetPropertyData(
            device_id,
            &addr,
            0,
            ptr::null(),
            &mut sz,
            (&mut str_ref as *mut CFStringRef).cast(),
        )
    };
    if rc != 0 || str_ref.is_null() {
        return None;
    }

    let mut out = [0u8; 128];
    // SAFETY: `str_ref` is a valid non-null `CFStringRef` returned by CoreAudio, and `out` is a
    // 128-byte writable buffer; we always release `str_ref` right after reading.
    let ok = unsafe {
        let ok = CFStringGetCString(
            str_ref,
            out.as_mut_ptr().cast(),
            out.len() as isize,
            K_CF_STRING_ENCODING_UTF8,
        );
        CFRelease(str_ref.cast());
        ok
    };
    if ok == 0 {
        return None;
    }
    let nul = out.iter().position(|&b| b == 0).unwrap_or(out.len());
    Some(String::from_utf8_lossy(&out[..nul]).into_owned())
}

/// Best-effort CoreAudio input device name/UID description for logging.
pub fn describe_input_device(device_id: u32) -> String {
    if device_id == K_AUDIO_OBJECT_UNKNOWN {
        return "unknown".to_string();
    }
    let name = copy_cfstring_prop(device_id, K_AUDIO_OBJECT_PROPERTY_NAME);
    let uid = copy_cfstring_prop(device_id, K_AUDIO_DEVICE_PROPERTY_DEVICE_UID);
    match (name, uid) {
        (Some(n), Some(u)) => format!("{n} ({u})"),
        (Some(n), None) => n,
        (None, Some(u)) => u,
        (None, None) => format!("device-{device_id}"),
    }
}

/// C ABI wrapper for [`mic_auth_status`].
#[no_mangle]
pub extern "C" fn mn_audio_mic_auth_status() -> i32 {
    mic_auth_status()
}

/// C ABI wrapper for [`describe_input_device`]. Always NUL-terminates `buf` if `len > 0`.
///
/// # Safety
/// If `buf` is non-null and `len > 0`, `buf` must point to at least `len` writable bytes.
#[no_mangle]
pub unsafe extern "C" fn mn_audio_describe_input_device(
    device_id: u32,
    buf: *mut c_char,
    len: usize,
) {
    if buf.is_null() || len == 0 {
        return;
    }
    let desc = describe_input_device(device_id);
    let bytes = desc.as_bytes();
    let copy_len = bytes.len().min(len - 1);
    // SAFETY: Caller guarantees `buf` points to `len` writable bytes and `copy_len < len`.
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr(), buf.cast::<u8>(), copy_len);
        *buf.add(copy_len) = 0;
    }
}
