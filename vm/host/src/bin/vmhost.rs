// Minimal Virtualization.framework host for the VM-route benchmarks: EFI-boots a raw disk image, NAT networking,
// serial console to a file, a virtiofs share and a vsock device. Usage:
//   vmhost <dir>   (dir holds disk.raw, seed.iso, efi.vars; console goes to dir/console.log)

use std::cell::{RefCell, UnsafeCell};
use std::ffi::c_void;
use std::mem::{align_of, offset_of, size_of};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use block2::RcBlock;
use dispatch2::{
    _dispatch_source_type_signal, dispatch_main, DispatchObject, DispatchQoS, DispatchQueue,
    DispatchQueueAttr, DispatchSource,
};
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol};
use objc2::{class, define_class, extern_protocol, msg_send, AnyThread, DefinedClass, Message};
use objc2_app_kit::{NSApplicationActivationPolicy, NSWindowStyleMask};
use objc2_foundation::{
    NSArray, NSData, NSError, NSFileManager, NSPoint, NSRect, NSSize, NSString, NSURL,
};

#[link(name = "Virtualization", kind = "framework")]
extern "C" {}

const VB_RING: usize = 4096;
const VB_SHM_SIZE: usize = 64 << 20;
const QOS_CLASS_USER_INTERACTIVE: u32 = 0x21;

const VZ_DISK_IMAGE_CACHING_MODE_CACHED: isize = 2;
const VZ_DISK_IMAGE_SYNCHRONIZATION_MODE_FSYNC: isize = 2;

extern "C" {
    static mut __stdoutp: *mut libc::FILE;
    fn pthread_set_qos_class_self_np(qos_class: u32, relative_priority: libc::c_int)
        -> libc::c_int;
}

#[repr(C, align(64))]
struct AlignedAtomicU64(AtomicU64);

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct VbCmd {
    kind: u32,
    a: u32,
    value: u64,
    payload: [u64; 6],
}

#[repr(C, align(4096))]
struct AlignedSlots([UnsafeCell<VbCmd>; VB_RING]);

// SAFETY: `AlignedSlots` is only accessed via SPSC ring indices synchronized by `head`/`tail`
// Acquire/Release atomics, matching `ring.h` / `host_ring.c`.
unsafe impl Sync for AlignedSlots {}

#[repr(C)]
struct VbShm {
    head: AlignedAtomicU64,
    tail: AlignedAtomicU64,
    fence_done: AlignedAtomicU64,
    sum: AlignedAtomicU64,
    stop: AlignedAtomicU64,
    slot: AlignedSlots,
}

const _: () = {
    assert!(size_of::<VbCmd>() == 64);
    assert!(align_of::<VbShm>() == 4096);
    assert!(offset_of!(VbShm, head) == 0);
    assert!(offset_of!(VbShm, tail) == 64);
    assert!(offset_of!(VbShm, fence_done) == 128);
    assert!(offset_of!(VbShm, sum) == 192);
    assert!(offset_of!(VbShm, stop) == 256);
    assert!(offset_of!(VbShm, slot) == 4096);
};

#[inline]
fn cpu_yield() {
    #[cfg(target_arch = "aarch64")]
    // SAFETY: `yield` is an architectural hint instruction with no memory or stack effects.
    unsafe {
        std::arch::asm!("yield", options(nomem, nostack, preserves_flags));
    }
    #[cfg(not(target_arch = "aarch64"))]
    std::hint::spin_loop();
}

// SAFETY: `s` must point to a valid, shared-memory-aligned `VbShm` mapped for the consumer's lifetime.
unsafe fn consume_ring(s: &VbShm) {
    // SAFETY: `pthread_set_qos_class_self_np` configures the current thread's QoS class.
    unsafe {
        pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0);
    }
    let mut tail = s.tail.0.load(Ordering::Relaxed);
    let mut sum: u64 = 0;
    while s.stop.0.load(Ordering::Relaxed) == 0 {
        let head = s.head.0.load(Ordering::Acquire);
        if head == tail {
            cpu_yield();
            continue;
        }
        while tail < head {
            let idx = (tail as usize) & (VB_RING - 1);
            // SAFETY: `idx` is masked to `VB_RING`, and `head` Acquire load synchronizes slot writes.
            let c = unsafe { ptr::read_volatile(s.slot.0[idx].get()) };
            sum = sum
                .wrapping_add(c.value)
                .wrapping_add(c.payload[0])
                .wrapping_add(c.payload[5]);
            if c.kind == 1 {
                s.fence_done.0.store(c.value, Ordering::Release);
            }
            tail += 1;
            s.tail.0.store(tail, Ordering::Release);
        }
        s.sum.0.store(sum, Ordering::Relaxed);
    }
}

fn spawn_consumer(shm: *const VbShm) -> JoinHandle<()> {
    let addr = shm as usize;
    // SAFETY: `shm` outlives the spawned consumer thread (either process-lifetime mmap or joined before drop).
    thread::spawn(move || unsafe {
        let s = &*(addr as *const VbShm);
        consume_ring(s);
    })
}

fn vb_start_consumer(shm: *mut c_void) {
    let _ = spawn_consumer(shm as *const VbShm);
}

#[inline]
fn push_cmd(s: &VbShm, head: &mut u64, tail_cache: &mut u64, kind: u32, v: u64) {
    while head.wrapping_sub(*tail_cache) == VB_RING as u64 {
        *tail_cache = s.tail.0.load(Ordering::Acquire);
    }
    let idx = (*head as usize) & (VB_RING - 1);
    let cmd = VbCmd {
        kind,
        a: 0,
        value: v,
        payload: [v, v + 1, v + 2, v + 3, v + 4, v + 5],
    };
    // SAFETY: `idx` is masked to `VB_RING` and `head - tail_cache < VB_RING`, so this slot is unconsumed.
    unsafe {
        ptr::write_volatile(s.slot.0[idx].get(), cmd);
    }
    *head += 1;
    s.head.0.store(*head, Ordering::Release);
}

struct AlignedShmBox(*mut VbShm);

impl AlignedShmBox {
    fn new_zeroed() -> Option<Self> {
        let mut raw: *mut c_void = ptr::null_mut();
        // SAFETY: `raw` is a valid out-pointer and `size_of::<VbShm>()` is a non-zero allocation size.
        let rc = unsafe { libc::posix_memalign(&mut raw, 16384, size_of::<VbShm>()) };
        if rc != 0 || raw.is_null() {
            return None;
        }
        // SAFETY: `posix_memalign` succeeded, so `raw` is valid to write `size_of::<VbShm>()` bytes.
        unsafe {
            ptr::write_bytes(raw as *mut u8, 0, size_of::<VbShm>());
        }
        Some(Self(raw as *mut VbShm))
    }

    fn as_ptr(&self) -> *const VbShm {
        self.0
    }
}

impl Drop for AlignedShmBox {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was allocated by `posix_memalign` and is freed once on drop.
            unsafe { libc::free(self.0 as *mut c_void) };
        }
    }
}

fn vb_baseline() {
    let Some(shm_box) = AlignedShmBox::new_zeroed() else {
        return;
    };
    // SAFETY: `shm_box` stays alive and zero-initialized for the duration of `vb_baseline`.
    let s = unsafe { &*shm_box.as_ptr() };
    let handle = spawn_consumer(shm_box.as_ptr());
    // SAFETY: Configures current thread QoS to UserInteractive.
    unsafe {
        pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0);
    }

    let mut head: u64 = 0;
    let mut tail_cache: u64 = 0;
    let n: u64 = 50_000_000;
    let t0 = Instant::now();
    for i in 0..n {
        push_cmd(s, &mut head, &mut tail_cache, 0, i);
    }
    while s.tail.0.load(Ordering::Acquire) != head {
        std::hint::spin_loop();
    }
    let t = t0.elapsed().as_secs_f64();
    println!(
        "host-baseline ring: {:.1} ns/cmd ({:.1} M cmd/s, {:.2} GB/s)",
        t / (n as f64) * 1e9,
        (n as f64) / t / 1e6,
        (n as f64) * 64.0 / t / 1e9
    );

    let fences: u64 = 1_000_000;
    let t0 = Instant::now();
    for i in 1..=fences {
        push_cmd(s, &mut head, &mut tail_cache, 1, i);
        while s.fence_done.0.load(Ordering::Acquire) != i {
            std::hint::spin_loop();
        }
    }
    let t = t0.elapsed().as_secs_f64();
    println!(
        "host-baseline fence round trip: {:.1} ns",
        t / (fences as f64) * 1e9
    );

    s.stop.0.store(1, Ordering::Relaxed);
    let _ = handle.join();
}

extern_protocol!(
    // SAFETY: Objective-C delegate protocol matching Virtualization SPI `VZCustomVirtioDeviceConfigurationDelegate`.
    #[allow(clippy::missing_safety_doc)]
    unsafe trait VZCustomVirtioDeviceConfigurationDelegate: NSObjectProtocol {
        #[unsafe(method(customVirtioConfiguration:didCreateDevice:))]
        fn custom_virtio_configuration_did_create_device(
            &self,
            configuration: &AnyObject,
            device: &AnyObject,
        );
    }
);

extern_protocol!(
    // SAFETY: Objective-C delegate protocol matching Virtualization SPI `VZCustomVirtioDeviceDelegate`.
    #[allow(clippy::missing_safety_doc)]
    unsafe trait VZCustomVirtioDeviceDelegate: NSObjectProtocol {
        #[optional]
        #[unsafe(method(customVirtioDeviceDidAcceptDriverOk:))]
        fn custom_virtio_device_did_accept_driver_ok(&self, device: &AnyObject);

        #[optional]
        #[unsafe(method(customVirtioDevice:didReceiveNotificationForQueue:))]
        fn custom_virtio_device_did_receive_notification_for_queue(
            &self,
            device: &AnyObject,
            queue: &AnyObject,
        );
    }
);

extern_protocol!(
    // SAFETY: Objective-C delegate protocol matching `VZVirtualMachineDelegate`.
    #[allow(clippy::missing_safety_doc)]
    unsafe trait VZVirtualMachineDelegate: NSObjectProtocol {
        #[optional]
        #[unsafe(method(guestDidStopVirtualMachine:))]
        fn guest_did_stop_virtual_machine(&self, virtual_machine: &AnyObject);

        #[optional]
        #[unsafe(method(virtualMachine:didStopWithError:))]
        fn virtual_machine_did_stop_with_error(&self, virtual_machine: &AnyObject, error: &NSError);
    }
);

struct VBDeviceIvars {
    mem: *mut c_void,
    device: RefCell<Option<Retained<AnyObject>>>,
}

impl Drop for VBDeviceIvars {
    fn drop(&mut self) {
        if !self.mem.is_null() && self.mem != libc::MAP_FAILED {
            // SAFETY: `self.mem` was mapped by `mmap` with length `VB_SHM_SIZE` in `VBDevice::new`.
            unsafe {
                libc::munmap(self.mem, VB_SHM_SIZE);
            }
        }
    }
}

define_class!(
    #[unsafe(super = NSObject)]
    #[ivars = VBDeviceIvars]
    struct VBDevice;

    // SAFETY: `VBDevice` inherits `NSObject` and delegates `NSObjectProtocol` to it.
    unsafe impl NSObjectProtocol for VBDevice {}

    // SAFETY: `VBDevice` implements `customVirtioConfiguration:didCreateDevice:` with matching Objective-C ABI.
    unsafe impl VZCustomVirtioDeviceConfigurationDelegate for VBDevice {
        #[unsafe(method(customVirtioConfiguration:didCreateDevice:))]
        fn custom_virtio_configuration_did_create_device(
            &self,
            _configuration: &AnyObject,
            device: &AnyObject,
        ) {
            *self.ivars().device.borrow_mut() = Some(device.retain());
            // SAFETY: `device` is a custom virtio device responding to `-setDelegate:`.
            unsafe {
                let _: () = msg_send![device, setDelegate: self];
            }
        }
    }

    // SAFETY: `VBDevice` implements `VZCustomVirtioDeviceDelegate` callbacks with matching Objective-C ABI.
    unsafe impl VZCustomVirtioDeviceDelegate for VBDevice {
        #[unsafe(method(customVirtioDeviceDidAcceptDriverOk:))]
        fn custom_virtio_device_did_accept_driver_ok(&self, device: &AnyObject) {
            // SAFETY: `device` responds to `-sharedMemoryRegions` returning an `NSArray`.
            let regions: Retained<NSArray<AnyObject>> =
                unsafe { msg_send![device, sharedMemoryRegions] };
            let region = regions.objectAtIndex(0);
            let mem = self.ivars().mem;
            let mem_addr = mem as usize;
            let block = RcBlock::new(move |err: *mut NSError| {
                if !err.is_null() {
                    // SAFETY: `err` is non-null and points to a valid `NSError` from Virtualization.
                    let e = unsafe { &*err };
                    println!("vbench: map failed: {}", e.localizedDescription());
                } else {
                    println!("vbench: shared memory mapped");
                    vb_start_consumer(mem_addr as *mut c_void);
                }
            });
            // SAFETY: `region` responds to `-mapMemory:atOffset:size:completionHandler:` and `mem` spans `VB_SHM_SIZE`.
            unsafe {
                let _: () = msg_send![
                    &region,
                    mapMemory: mem,
                    atOffset: 0u64,
                    size: VB_SHM_SIZE as u64,
                    completionHandler: &*block
                ];
            }
        }

        #[unsafe(method(customVirtioDevice:didReceiveNotificationForQueue:))]
        fn custom_virtio_device_did_receive_notification_for_queue(
            &self,
            _device: &AnyObject,
            queue: &AnyObject,
        ) {
            // SAFETY: `queue` responds to `-nextElement` returning `Option<Retained<AnyObject>>`.
            while let Some(e) = unsafe { msg_send![queue, nextElement] } {
                let e: Retained<AnyObject> = e;
                let mut v: u64 = 0;
                // SAFETY: `e` responds to `-readBytesIntoBuffer:exactLength:error:` with an 8-byte buffer.
                let _: Result<(), Retained<NSError>> = unsafe {
                    msg_send![
                        &e,
                        readBytesIntoBuffer: (&mut v as *mut u64 as *mut c_void),
                        exactLength: 8usize,
                        error: _
                    ]
                };
                v = v.wrapping_add(1);
                // SAFETY: `e` responds to `-writeBuffer:exactLength:error:` with an 8-byte buffer.
                let _: Result<(), Retained<NSError>> = unsafe {
                    msg_send![
                        &e,
                        writeBuffer: (&mut v as *mut u64 as *mut c_void),
                        exactLength: 8usize,
                        error: _
                    ]
                };
                // SAFETY: `e` responds to `-returnToQueue`.
                let _: () = unsafe { msg_send![&e, returnToQueue] };
            }
        }
    }
);

impl VBDevice {
    fn new() -> Retained<Self> {
        // SAFETY: Anonymous shared `mmap` allocation of `VB_SHM_SIZE` bytes; checked for `MAP_FAILED`.
        let mem = unsafe {
            libc::mmap(
                ptr::null_mut(),
                VB_SHM_SIZE,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_ANON | libc::MAP_SHARED,
                -1,
                0,
            )
        };
        if mem == libc::MAP_FAILED {
            fail("vbench: mmap failed");
        }
        let this = Self::alloc().set_ivars(VBDeviceIvars {
            mem,
            device: RefCell::new(None),
        });
        // SAFETY: `super(this)` invokes `-[NSObject init]` on the allocated `VBDevice`.
        unsafe { msg_send![super(this), init] }
    }
}

define_class!(
    #[unsafe(super = NSObject)]
    struct Watcher;

    // SAFETY: `Watcher` inherits `NSObject` and delegates `NSObjectProtocol` to it.
    unsafe impl NSObjectProtocol for Watcher {}

    // SAFETY: `Watcher` implements `VZVirtualMachineDelegate` methods with matching Objective-C ABI.
    unsafe impl VZVirtualMachineDelegate for Watcher {
        #[unsafe(method(guestDidStopVirtualMachine:))]
        fn guest_did_stop_virtual_machine(&self, _virtual_machine: &AnyObject) {
            println!("guest stopped");
            std::process::exit(0);
        }

        #[unsafe(method(virtualMachine:didStopWithError:))]
        fn virtual_machine_did_stop_with_error(
            &self,
            _virtual_machine: &AnyObject,
            error: &NSError,
        ) {
            fail(&format!("stopped: {}", error.localizedDescription()));
        }
    }
);

impl Watcher {
    fn new() -> Retained<Self> {
        let this = Self::alloc().set_ivars(());
        // SAFETY: `super(this)` invokes `-[NSObject init]` on the allocated `Watcher`.
        unsafe { msg_send![super(this), init] }
    }
}

fn fail(s: &str) -> ! {
    eprintln!("{s}");
    std::process::exit(1);
}

fn ns(s: &str) -> Retained<NSString> {
    NSString::from_str(s)
}

fn file_url(path: &Path) -> Retained<NSURL> {
    NSURL::fileURLWithPath(&ns(&path.to_string_lossy()))
}

fn make_fs_share(tag: &str, path: &Path) -> Retained<AnyObject> {
    // SAFETY: Virtualization classes and selectors match Apple's Virtualization.framework API.
    unsafe {
        let fs_alloc: Allocated<AnyObject> =
            msg_send![class!(VZVirtioFileSystemDeviceConfiguration), alloc];
        let fs: Retained<AnyObject> = msg_send![fs_alloc, initWithTag: &*ns(tag)];

        let sd_alloc: Allocated<AnyObject> = msg_send![class!(VZSharedDirectory), alloc];
        let shared_dir: Retained<AnyObject> =
            msg_send![sd_alloc, initWithURL: &*file_url(path), readOnly: false];

        let sds_alloc: Allocated<AnyObject> = msg_send![class!(VZSingleDirectoryShare), alloc];
        let single_share: Retained<AnyObject> =
            msg_send![sds_alloc, initWithDirectory: &*shared_dir];

        let _: () = msg_send![&fs, setShare: Some(&*single_share)];
        fs
    }
}

fn parse_vm_shares(raw: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for item in raw.split(',') {
        if item.is_empty() {
            continue;
        }
        if let Some((tag, path)) = item.split_once('=') {
            if !tag.is_empty() && !path.is_empty() {
                out.push((tag.to_string(), path.to_string()));
            }
        }
    }
    out
}

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}

fn main() {
    // SAFETY: `__stdoutp` is a valid C `FILE*` for stdout; `_IONBF` sets unbuffered mode.
    unsafe {
        libc::setvbuf(__stdoutp, ptr::null_mut(), libc::_IONBF, 0);
    }

    let args: Vec<String> = std::env::args().collect();
    if args.get(2).map(String::as_str) == Some("baseline") {
        vb_baseline();
        std::process::exit(0);
    }
    let Some(dir_arg) = args.get(1) else {
        fail("usage: vmhost <dir> [baseline]");
    };
    let dir = PathBuf::from(dir_arg);

    let cpus: usize = env_or("VM_CPUS", "8")
        .parse()
        .unwrap_or_else(|e| fail(&format!("invalid VM_CPUS: {e}")));
    let mem_gb: u64 = env_or("VM_MEM_GB", "12")
        .parse()
        .unwrap_or_else(|e| fail(&format!("invalid VM_MEM_GB: {e}")));

    // SAFETY: `VZVirtualMachineConfiguration` responds to `+new`, `-setCPUCount:`, and `-setMemorySize:`.
    let config: Retained<AnyObject> =
        unsafe { msg_send![class!(VZVirtualMachineConfiguration), new] };
    // SAFETY: Same as above (`config` is a valid `VZVirtualMachineConfiguration`).
    unsafe {
        let _: () = msg_send![&config, setCPUCount: cpus];
        let _: () = msg_send![&config, setMemorySize: mem_gb << 30];
    }

    // Platform & machine identifier
    // SAFETY: `VZGenericPlatformConfiguration` responds to `+new`.
    let platform: Retained<AnyObject> =
        unsafe { msg_send![class!(VZGenericPlatformConfiguration), new] };
    let id_path = dir.join("machine.id");
    let restored_id: Option<Retained<AnyObject>> = std::fs::read(&id_path).ok().and_then(|bytes| {
        let data = NSData::with_bytes(&bytes);
        // SAFETY: `VZGenericMachineIdentifier` responds to `-initWithDataRepresentation:`.
        unsafe {
            let alloc: Allocated<AnyObject> = msg_send![class!(VZGenericMachineIdentifier), alloc];
            msg_send![alloc, initWithDataRepresentation: &*data]
        }
    });
    if let Some(id) = restored_id {
        // SAFETY: `platform` responds to `-setMachineIdentifier:`.
        unsafe {
            let _: () = msg_send![&platform, setMachineIdentifier: &*id];
        }
    } else {
        // SAFETY: `platform` responds to `-machineIdentifier` and `id` responds to `-dataRepresentation`.
        let id: Retained<AnyObject> = unsafe { msg_send![&platform, machineIdentifier] };
        // SAFETY: `id` is a valid `VZGenericMachineIdentifier` returning `NSData`.
        let data: Retained<NSData> = unsafe { msg_send![&id, dataRepresentation] };
        if let Err(e) = std::fs::write(&id_path, data.to_vec()) {
            fail(&format!("machine.id write failed: {e}"));
        }
    }
    // SAFETY: `config` responds to `-setPlatform:`.
    unsafe {
        let _: () = msg_send![&config, setPlatform: &*platform];
    }

    // EFI variable store & optional Secure Boot
    let vars_path = dir.join("efi.vars");
    let vars_url = file_url(&vars_path);
    let store: Retained<AnyObject> = if vars_path.exists() {
        // SAFETY: `VZEFIVariableStore` responds to `-initWithURL:`.
        unsafe {
            let alloc: Allocated<AnyObject> = msg_send![class!(VZEFIVariableStore), alloc];
            msg_send![alloc, initWithURL: &*vars_url]
        }
    } else {
        // SAFETY: `VZEFIVariableStore` responds to `-initCreatingVariableStoreAtURL:options:error:`.
        let res: Result<Retained<AnyObject>, Retained<NSError>> = unsafe {
            let alloc: Allocated<AnyObject> = msg_send![class!(VZEFIVariableStore), alloc];
            msg_send![alloc, initCreatingVariableStoreAtURL: &*vars_url, options: 0usize, error: _]
        };
        res.unwrap_or_else(|e| {
            fail(&format!(
                "efi.vars create failed: {}",
                e.localizedDescription()
            ))
        })
    };
    if std::env::var("VM_SECUREBOOT").as_deref() == Ok("1") {
        // SAFETY: `store` responds to `-enrollDefaultSecureBootSignaturesWithError:`.
        let enroll: Result<(), Retained<NSError>> =
            unsafe { msg_send![&store, enrollDefaultSecureBootSignaturesWithError: _] };
        if let Err(e) = enroll {
            fail(&format!("secure boot: {}", e.localizedDescription()));
        }
        // SAFETY: `store` responds to `-enableSecureBootUsingDefaultPlatformKeyWithError:`.
        let enable: Result<(), Retained<NSError>> =
            unsafe { msg_send![&store, enableSecureBootUsingDefaultPlatformKeyWithError: _] };
        if let Err(e) = enable {
            println!(
                "secure boot: {} (already enabled?)",
                e.localizedDescription()
            );
        }
        println!("secure boot: enrolled and enabled");
    }
    // SAFETY: `VZEFIBootLoader` responds to `+new`.
    let boot: Retained<AnyObject> = unsafe { msg_send![class!(VZEFIBootLoader), new] };
    // SAFETY: `boot` and `config` respond to `-setVariableStore:` and `-setBootLoader:`.
    unsafe {
        let _: () = msg_send![&boot, setVariableStore: Some(&*store)];
        let _: () = msg_send![&config, setBootLoader: &*boot];
    }

    // Storage devices
    let mut disks: Vec<Retained<AnyObject>> = Vec::new();
    let disk_url = file_url(&dir.join("disk.raw"));
    // SAFETY: `VZDiskImageStorageDeviceAttachment` responds to `-initWithURL:readOnly:cachingMode:synchronizationMode:error:`.
    let disk_att: Retained<AnyObject> = unsafe {
        let alloc: Allocated<AnyObject> =
            msg_send![class!(VZDiskImageStorageDeviceAttachment), alloc];
        let res: Result<Retained<AnyObject>, Retained<NSError>> = msg_send![
            alloc,
            initWithURL: &*disk_url,
            readOnly: false,
            cachingMode: VZ_DISK_IMAGE_CACHING_MODE_CACHED,
            synchronizationMode: VZ_DISK_IMAGE_SYNCHRONIZATION_MODE_FSYNC,
            error: _
        ];
        res.unwrap_or_else(|e| {
            fail(&format!(
                "disk.raw attach failed: {}",
                e.localizedDescription()
            ))
        })
    };
    // SAFETY: `VZVirtioBlockDeviceConfiguration` responds to `-initWithAttachment:`.
    let disk_dev: Retained<AnyObject> = unsafe {
        let alloc: Allocated<AnyObject> =
            msg_send![class!(VZVirtioBlockDeviceConfiguration), alloc];
        msg_send![alloc, initWithAttachment: &*disk_att]
    };
    disks.push(disk_dev);

    let seed_path = dir.join("seed.iso");
    if seed_path.exists() {
        let seed_url = file_url(&seed_path);
        // SAFETY: `VZDiskImageStorageDeviceAttachment` responds to `-initWithURL:readOnly:error:`.
        let seed_att: Retained<AnyObject> = unsafe {
            let alloc: Allocated<AnyObject> =
                msg_send![class!(VZDiskImageStorageDeviceAttachment), alloc];
            let res: Result<Retained<AnyObject>, Retained<NSError>> = msg_send![
                alloc,
                initWithURL: &*seed_url,
                readOnly: true,
                error: _
            ];
            res.unwrap_or_else(|e| {
                fail(&format!(
                    "seed.iso attach failed: {}",
                    e.localizedDescription()
                ))
            })
        };
        // SAFETY: `VZVirtioBlockDeviceConfiguration` responds to `-initWithAttachment:`.
        let seed_dev: Retained<AnyObject> = unsafe {
            let alloc: Allocated<AnyObject> =
                msg_send![class!(VZVirtioBlockDeviceConfiguration), alloc];
            msg_send![alloc, initWithAttachment: &*seed_att]
        };
        disks.push(seed_dev);
    }
    let disks_arr = NSArray::from_retained_slice(&disks);
    // SAFETY: `config` responds to `-setStorageDevices:`.
    unsafe {
        let _: () = msg_send![&config, setStorageDevices: &*disks_arr];
    }

    // Network device
    // SAFETY: `VZVirtioNetworkDeviceConfiguration` responds to `+new`.
    let net: Retained<AnyObject> =
        unsafe { msg_send![class!(VZVirtioNetworkDeviceConfiguration), new] };
    // SAFETY: `VZNATNetworkDeviceAttachment` responds to `+new`.
    let nat: Retained<AnyObject> = unsafe { msg_send![class!(VZNATNetworkDeviceAttachment), new] };
    let mac_str = env_or("VM_MAC", "52:54:00:ea:c0:01");
    // SAFETY: `VZMACAddress` responds to `-initWithString:` returning an optional `VZMACAddress`.
    let mac: Option<Retained<AnyObject>> = unsafe {
        let alloc: Allocated<AnyObject> = msg_send![class!(VZMACAddress), alloc];
        msg_send![alloc, initWithString: &*ns(&mac_str)]
    };
    let mac = mac.unwrap_or_else(|| fail(&format!("invalid VM_MAC: {mac_str}")));
    // SAFETY: `net` responds to `-setAttachment:` and `-setMACAddress:`.
    unsafe {
        let _: () = msg_send![&net, setAttachment: Some(&*nat)];
        let _: () = msg_send![&net, setMACAddress: &*mac];
    }
    let net_arr = NSArray::from_retained_slice(&[net]);
    // SAFETY: `config` responds to `-setNetworkDevices:`.
    unsafe {
        let _: () = msg_send![&config, setNetworkDevices: &*net_arr];
    }

    // Serial console
    let console_path = dir.join("console.log");
    // SAFETY: `NSFileManager` creates the empty console file on the main thread.
    unsafe {
        NSFileManager::defaultManager().createFileAtPath_contents_attributes(
            &ns(&console_path.to_string_lossy()),
            None,
            None,
        );
    }
    // SAFETY: `VZFileSerialPortAttachment` responds to `-initWithURL:append:error:`.
    let console_att: Retained<AnyObject> = unsafe {
        let alloc: Allocated<AnyObject> = msg_send![class!(VZFileSerialPortAttachment), alloc];
        let res: Result<Retained<AnyObject>, Retained<NSError>> = msg_send![
            alloc,
            initWithURL: &*file_url(&console_path),
            append: true,
            error: _
        ];
        res.unwrap_or_else(|e| {
            fail(&format!(
                "console.log attach failed: {}",
                e.localizedDescription()
            ))
        })
    };
    // SAFETY: `VZVirtioConsoleDeviceSerialPortConfiguration` responds to `+new`.
    let serial: Retained<AnyObject> =
        unsafe { msg_send![class!(VZVirtioConsoleDeviceSerialPortConfiguration), new] };
    // SAFETY: `serial` responds to `-setAttachment:`.
    unsafe {
        let _: () = msg_send![&serial, setAttachment: Some(&*console_att)];
    }
    let serial_arr = NSArray::from_retained_slice(&[serial]);
    // SAFETY: `config` responds to `-setSerialPorts:`.
    unsafe {
        let _: () = msg_send![&config, setSerialPorts: &*serial_arr];
    }

    // Directory sharing (virtiofs)
    let mut shares: Vec<Retained<AnyObject>> = vec![make_fs_share("share", &dir.join("share"))];
    if let Ok(extra) = std::env::var("VM_SHARES") {
        for (tag, path) in parse_vm_shares(&extra) {
            shares.push(make_fs_share(&tag, Path::new(&path)));
        }
    }
    if std::env::var("VM_ROSETTA").as_deref() == Ok("1") {
        // SAFETY: `VZVirtioFileSystemDeviceConfiguration` responds to `-initWithTag:`.
        let rosetta_fs: Retained<AnyObject> = unsafe {
            let alloc: Allocated<AnyObject> =
                msg_send![class!(VZVirtioFileSystemDeviceConfiguration), alloc];
            msg_send![alloc, initWithTag: &*ns("rosetta")]
        };
        // SAFETY: `VZLinuxRosettaDirectoryShare` responds to `-initWithError:`.
        let rosetta_share: Retained<AnyObject> = unsafe {
            let alloc: Allocated<AnyObject> =
                msg_send![class!(VZLinuxRosettaDirectoryShare), alloc];
            let res: Result<Retained<AnyObject>, Retained<NSError>> =
                msg_send![alloc, initWithError: _];
            res.unwrap_or_else(|e| fail(&format!("rosetta failed: {}", e.localizedDescription())))
        };
        // SAFETY: `rosetta_fs` responds to `-setShare:`.
        unsafe {
            let _: () = msg_send![&rosetta_fs, setShare: Some(&*rosetta_share)];
        }
        shares.push(rosetta_fs);
    }
    let shares_arr = NSArray::from_retained_slice(&shares);
    // SAFETY: `config` responds to `-setDirectorySharingDevices:`.
    unsafe {
        let _: () = msg_send![&config, setDirectorySharingDevices: &*shares_arr];
    }

    // Socket, entropy, memory balloon
    // SAFETY: Virtualization device configuration classes respond to `+new`.
    let sock: Retained<AnyObject> =
        unsafe { msg_send![class!(VZVirtioSocketDeviceConfiguration), new] };
    // SAFETY: Same as above (`VZVirtioEntropyDeviceConfiguration +new`).
    let ent: Retained<AnyObject> =
        unsafe { msg_send![class!(VZVirtioEntropyDeviceConfiguration), new] };
    // SAFETY: Same as above (`VZVirtioTraditionalMemoryBalloonDeviceConfiguration +new`).
    let bal: Retained<AnyObject> = unsafe {
        msg_send![
            class!(VZVirtioTraditionalMemoryBalloonDeviceConfiguration),
            new
        ]
    };
    let sock_arr = NSArray::from_retained_slice(&[sock]);
    let ent_arr = NSArray::from_retained_slice(&[ent]);
    let bal_arr = NSArray::from_retained_slice(&[bal]);
    // SAFETY: `config` responds to `-setSocketDevices:`, `-setEntropyDevices:`, and `-setMemoryBalloonDevices:`.
    unsafe {
        let _: () = msg_send![&config, setSocketDevices: &*sock_arr];
        let _: () = msg_send![&config, setEntropyDevices: &*ent_arr];
        let _: () = msg_send![&config, setMemoryBalloonDevices: &*bal_arr];
    }

    // Benchmark transport (VM_VBENCH=1)
    let _vb_device = if std::env::var("VM_VBENCH").as_deref() == Ok("1") {
        let vb_device = VBDevice::new();
        // SAFETY: `VZCustomVirtioDeviceConfiguration` responds to `+new`.
        let c: Retained<AnyObject> =
            unsafe { msg_send![class!(VZCustomVirtioDeviceConfiguration), new] };
        // SAFETY: `VZVirtioSharedMemoryRegionConfiguration` responds to `-initWithRegionID:size:`.
        let region: Retained<AnyObject> = unsafe {
            let alloc: Allocated<AnyObject> =
                msg_send![class!(VZVirtioSharedMemoryRegionConfiguration), alloc];
            msg_send![alloc, initWithRegionID: 0u8, size: VB_SHM_SIZE as u64]
        };
        let regions_arr = NSArray::from_retained_slice(&[region]);
        let attr = DispatchQueueAttr::with_qos_class(
            DispatchQueueAttr::SERIAL,
            DispatchQoS::UserInteractive,
            0,
        );
        let queue = DispatchQueue::new("vbench", Some(&attr));
        // SAFETY: `VZCustomVirtioDeviceDelegateProvider` responds to `-initWithDeviceQueue:delegate:`.
        let provider: Retained<AnyObject> = unsafe {
            let alloc: Allocated<AnyObject> =
                msg_send![class!(VZCustomVirtioDeviceDelegateProvider), alloc];
            msg_send![alloc, initWithDeviceQueue: &*queue, delegate: &*vb_device]
        };
        // SAFETY: `c` is a `VZCustomVirtioDeviceConfiguration` responding to these setters.
        unsafe {
            let _: () = msg_send![&c, setDeviceID: 63u16];
            let _: () = msg_send![&c, setPCIClassID: 0xffu8];
            let _: () = msg_send![&c, setPCISubclassID: 0u8];
            let _: () = msg_send![&c, setVirtioQueueCount: 1u16];
            let _: () = msg_send![&c, setSharedMemoryRegions: &*regions_arr];
            let _: () = msg_send![&c, setProvider: Some(&*provider)];
        }
        let custom_arr = NSArray::from_retained_slice(&[c]);
        // SAFETY: `config` responds to `-setCustomVirtioDevices:`.
        unsafe {
            let _: () = msg_send![&config, setCustomVirtioDevices: &*custom_arr];
        }
        Some(vb_device)
    } else {
        None
    };

    // GUI devices (VM_GUI=1)
    let gui = std::env::var("VM_GUI").as_deref() == Ok("1");
    if gui {
        // SAFETY: `VZVirtioGraphicsDeviceConfiguration` responds to `+new`.
        let gpu: Retained<AnyObject> =
            unsafe { msg_send![class!(VZVirtioGraphicsDeviceConfiguration), new] };
        // SAFETY: `VZVirtioGraphicsScanoutConfiguration` responds to `-initWithWidthInPixels:heightInPixels:`.
        let scanout: Retained<AnyObject> = unsafe {
            let alloc: Allocated<AnyObject> =
                msg_send![class!(VZVirtioGraphicsScanoutConfiguration), alloc];
            msg_send![alloc, initWithWidthInPixels: 2560isize, heightInPixels: 1600isize]
        };
        let scanouts_arr = NSArray::from_retained_slice(&[scanout]);
        // SAFETY: `gpu` responds to `-setScanouts:`.
        unsafe {
            let _: () = msg_send![&gpu, setScanouts: &*scanouts_arr];
        }
        let gpu_arr = NSArray::from_retained_slice(&[gpu]);

        // SAFETY: `VZUSBKeyboardConfiguration` responds to `+new`.
        let kbd: Retained<AnyObject> =
            unsafe { msg_send![class!(VZUSBKeyboardConfiguration), new] };
        let kbd_arr = NSArray::from_retained_slice(&[kbd]);

        // SAFETY: `VZUSBScreenCoordinatePointingDeviceConfiguration` responds to `+new`.
        let ptr_dev: Retained<AnyObject> = unsafe {
            msg_send![
                class!(VZUSBScreenCoordinatePointingDeviceConfiguration),
                new
            ]
        };
        let ptr_arr = NSArray::from_retained_slice(&[ptr_dev]);

        // SAFETY: `VZVirtioSoundDeviceConfiguration` responds to `+new`.
        let sound: Retained<AnyObject> =
            unsafe { msg_send![class!(VZVirtioSoundDeviceConfiguration), new] };
        // SAFETY: `VZVirtioSoundDeviceOutputStreamConfiguration` responds to `+new`.
        let out: Retained<AnyObject> =
            unsafe { msg_send![class!(VZVirtioSoundDeviceOutputStreamConfiguration), new] };
        // SAFETY: `VZHostAudioOutputStreamSink` responds to `+new`.
        let sink: Retained<AnyObject> =
            unsafe { msg_send![class!(VZHostAudioOutputStreamSink), new] };
        // SAFETY: `out` responds to `-setSink:`.
        unsafe {
            let _: () = msg_send![&out, setSink: Some(&*sink)];
        }
        let streams_arr = NSArray::from_retained_slice(&[out]);
        // SAFETY: `sound` responds to `-setStreams:`.
        unsafe {
            let _: () = msg_send![&sound, setStreams: &*streams_arr];
        }
        let audio_arr = NSArray::from_retained_slice(&[sound]);

        // SAFETY: `config` responds to these device-array setters.
        unsafe {
            let _: () = msg_send![&config, setGraphicsDevices: &*gpu_arr];
            let _: () = msg_send![&config, setKeyboards: &*kbd_arr];
            let _: () = msg_send![&config, setPointingDevices: &*ptr_arr];
            let _: () = msg_send![&config, setAudioDevices: &*audio_arr];
        }
    }

    // Validate and start VM
    // SAFETY: `config` responds to `-validateWithError:`.
    let validate_res: Result<(), Retained<NSError>> =
        unsafe { msg_send![&config, validateWithError: _] };
    if let Err(e) = validate_res {
        fail(&format!(
            "invalid configuration: {}",
            e.localizedDescription()
        ));
    }

    // SAFETY: `VZVirtualMachine` responds to `-initWithConfiguration:`.
    let vm: Retained<AnyObject> = unsafe {
        let alloc: Allocated<AnyObject> = msg_send![class!(VZVirtualMachine), alloc];
        msg_send![alloc, initWithConfiguration: &*config]
    };
    let watcher = Watcher::new();
    // SAFETY: `vm` responds to `-setDelegate:` and `watcher` stays alive for the event loop.
    unsafe {
        let _: () = msg_send![&vm, setDelegate: Some(&*watcher)];
    }

    let start_block = RcBlock::new(move |err: *mut NSError| {
        if !err.is_null() {
            // SAFETY: `err` is non-null and points to a valid `NSError` from Virtualization.
            let e = unsafe { &*err };
            fail(&format!("start failed: {}", e.localizedDescription()));
        }
        println!("started");
    });
    // SAFETY: `vm` responds to `-startWithCompletionHandler:`.
    unsafe {
        let _: () = msg_send![&vm, startWithCompletionHandler: &*start_block];
    }

    // SIGTERM handler
    // SAFETY: Ignores default SIGTERM disposition so the GCD signal source handles it.
    unsafe {
        libc::signal(libc::SIGTERM, libc::SIG_IGN);
    }
    // SAFETY: `_dispatch_source_type_signal` is a valid libdispatch source type for `SIGTERM`.
    let term = unsafe {
        DispatchSource::new(
            (&raw const _dispatch_source_type_signal).cast_mut(),
            libc::SIGTERM as usize,
            0,
            Some(DispatchQueue::main()),
        )
    };
    let vm_raw = Retained::as_ptr(&vm) as usize;
    // SAFETY: `vm` stays retained until process exit (kept alive by the GUI run loop or `_keep`).
    let term_block = RcBlock::new(move || unsafe {
        let vm_obj = &*(vm_raw as *const AnyObject);
        let can_stop: bool = msg_send![vm_obj, canRequestStop];
        if can_stop {
            let _: Result<(), Retained<NSError>> = msg_send![vm_obj, requestStopWithError: _];
        } else {
            std::process::exit(0);
        }
    });
    // SAFETY: `term_block` is valid for the lifetime of `term`.
    unsafe {
        term.set_event_handler_with_block(RcBlock::as_ptr(&term_block));
    }
    term.resume();

    if gui {
        // SAFETY: `NSApplication` responds to `+sharedApplication` on the main thread.
        let app: Retained<AnyObject> =
            unsafe { msg_send![class!(NSApplication), sharedApplication] };
        // SAFETY: `app` responds to `-setActivationPolicy:`.
        unsafe {
            let _: () =
                msg_send![&app, setActivationPolicy: NSApplicationActivationPolicy::Regular];
        }
        let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1280.0, 800.0));
        let style = NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Miniaturizable
            | NSWindowStyleMask::Resizable;
        // SAFETY: `NSWindow` responds to `-initWithContentRect:styleMask:backing:defer:`.
        let window: Retained<AnyObject> = unsafe {
            let alloc: Allocated<AnyObject> = msg_send![class!(NSWindow), alloc];
            msg_send![
                alloc,
                initWithContentRect: rect,
                styleMask: style,
                backing: 2usize,
                defer: false
            ]
        };
        // SAFETY: `window` responds to `-setTitle:`.
        unsafe {
            let _: () = msg_send![&window, setTitle: &*ns("MacNeutron EAC VM")];
        }

        // SAFETY: `VZVirtualMachineView` responds to `+new`.
        let view: Retained<AnyObject> = unsafe { msg_send![class!(VZVirtualMachineView), new] };
        // SAFETY: `view`, `window`, and `app` respond to their AppKit/Virtualization configuration selectors.
        unsafe {
            let _: () = msg_send![&view, setVirtualMachine: Some(&*vm)];
            let _: () = msg_send![&view, setCapturesSystemKeys: true];
            let _: () = msg_send![&view, setAutomaticallyReconfiguresDisplay: true];
            let _: () = msg_send![&window, setContentView: Some(&*view)];
            let _: () = msg_send![&window, center];
            let _: () = msg_send![&window, makeKeyAndOrderFront: ptr::null::<AnyObject>()];
            let _: () = msg_send![&app, activateIgnoringOtherApps: true];
            let _: () = msg_send![&app, run];
        }
    } else {
        let _keep = (watcher, vm, term, term_block);
        dispatch_main();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vb_shm_layout() {
        assert_eq!(size_of::<VbCmd>(), 64);
        assert_eq!(align_of::<VbShm>(), 4096);
        assert_eq!(offset_of!(VbShm, head), 0);
        assert_eq!(offset_of!(VbShm, tail), 64);
        assert_eq!(offset_of!(VbShm, fence_done), 128);
        assert_eq!(offset_of!(VbShm, sum), 192);
        assert_eq!(offset_of!(VbShm, stop), 256);
        assert_eq!(offset_of!(VbShm, slot), 4096);
    }

    #[test]
    fn ring_consumer_and_fence_ping_pong() {
        let shm_box = AlignedShmBox::new_zeroed().expect("posix_memalign failed");
        // SAFETY: `shm_box` stays alive and zero-initialized until `handle.join()` completes.
        let s = unsafe { &*shm_box.as_ptr() };
        let handle = spawn_consumer(shm_box.as_ptr());

        let mut head: u64 = 0;
        let mut tail_cache: u64 = 0;

        // Push more than VB_RING (4096) commands to exercise ring wrap-around & backpressure.
        let batch: u64 = 10_000;
        let mut expected_sum: u64 = 0;
        for i in 0..batch {
            push_cmd(s, &mut head, &mut tail_cache, 0, i);
            expected_sum = expected_sum
                .wrapping_add(i)
                .wrapping_add(i)
                .wrapping_add(i + 5);
        }
        while s.tail.0.load(Ordering::Acquire) != head {
            std::hint::spin_loop();
        }
        assert_eq!(s.sum.0.load(Ordering::Relaxed), expected_sum);

        // Exercise fence round-trip ping-pong (kind = 1).
        for fence in 1..=100u64 {
            push_cmd(s, &mut head, &mut tail_cache, 1, fence);
            while s.fence_done.0.load(Ordering::Acquire) != fence {
                std::hint::spin_loop();
            }
            expected_sum = expected_sum
                .wrapping_add(fence)
                .wrapping_add(fence)
                .wrapping_add(fence + 5);
        }
        assert_eq!(s.tail.0.load(Ordering::Acquire), head);
        assert_eq!(s.sum.0.load(Ordering::Relaxed), expected_sum);

        s.stop.0.store(1, Ordering::Relaxed);
        handle.join().unwrap();
    }

    #[test]
    fn parse_vm_shares_cases() {
        assert_eq!(
            parse_vm_shares("a=/tmp/a,b=/tmp/b=c,,bad,=no_tag,no_path="),
            vec![
                ("a".to_string(), "/tmp/a".to_string()),
                ("b".to_string(), "/tmp/b=c".to_string()),
            ]
        );
    }
}
