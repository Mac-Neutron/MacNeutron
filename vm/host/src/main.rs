// MacNeutronVM: boots the EAC guest (Fedora's signed kernel, our EROFS images) in a libkrun microVM, in this process.
// A 1:1 Rust translation of the Swift host (macneutron-vm.swift); see that file's header for the full interface. The
// guest's virtio-gpu has the dxmt context, served by the Metal transport's executor in this process.
//   macneutron-vm --images <dir> --share <dir> [--cpus N] [--ram-mib M] [--console <file>] [--timeout <s>]
//                 [--steam-appid <id> [--steam-map <host dir>=<guest dir>]] [--state <file>] [--metal-test-ops]
//                 [--user-share <tag>=<host dir>]... [--ro-share <tag>=<host dir>]... [--tpm <dir>]
mod ffi;

use ffi::*;
use macneutron_vm::{appkit, audio, esp, gamepad, input, metal_cache, tpm};
use mn_d3d_host::dispatch::{
    mn_d3d_set_dir, mn_d3d_set_trace, mn_vm_dispatch, mn_vm_dispatch_test, mn_vm_hooks,
};
use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::io::Write as _;
use std::os::raw::{c_char, c_int, c_void};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

const MN_AUDIO_PORT: u32 = 5102;
const STEAM_VSOCK_PORT: u32 = 5101;

unsafe extern "C" fn input_event_rx_from_fd(
    fd: c_int,
    read_size: usize,
    flags: u64,
) -> *mut c_void {
    // SAFETY: thin wrapper over the libkrun declaration.
    unsafe { krun_event_rx_from_fd(fd, read_size, flags).cast() }
}

static INPUT_HOST_FNS: input::KrunInputHostFns = input::KrunInputHostFns {
    vtable_handle_new: krun_vtable_handle_new,
    event_rx_from_fd: input_event_rx_from_fd,
};

/// The console-copy thread and the Steam child both need a plain C string for the life of the process; leaking a
/// handful of strings mirrors the Swift host's `strdup`-and-never-free kstr().
fn kstr(s: &str) -> KrunStr {
    let cs = CString::new(s).unwrap_or_else(|_| CString::new("").unwrap());
    let p = cs.into_raw();
    KrunStr {
        data: p as *const c_char,
        len: s.len(),
    }
}

fn kpath(s: &str) -> KrunPath {
    let k = kstr(s);
    KrunPath {
        data: k.data as *const u8,
        len: k.len,
    }
}

fn cstring(s: &str) -> CString {
    CString::new(s).unwrap_or_else(|_| CString::new("").unwrap())
}

static ESP_UNLINK_PATH: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

fn unlink_esp_if_present() {
    if let Ok(mut guard) = ESP_UNLINK_PATH.lock() {
        if let Some(p) = guard.take() {
            let _ = std::fs::remove_file(&p);
        }
    }
}

fn fail(code: i32, s: &str) -> ! {
    unlink_esp_if_present();
    eprintln!("{}", s);
    unsafe { _exit(code) }
}

fn errno() -> i32 {
    unsafe { *__error() }
}

fn sysctl_opt_int(name: &str) -> Option<i32> {
    let cs = cstring(name);
    let mut v: i32 = 0;
    let mut n = std::mem::size_of::<i32>();
    let rc = unsafe {
        sysctlbyname(
            cs.as_ptr(),
            &mut v as *mut i32 as *mut c_void,
            &mut n,
            ptr::null_mut(),
            0,
        )
    };
    if rc == 0 {
        Some(v)
    } else {
        None
    }
}

fn sysctl_int(name: &str) -> i64 {
    sysctl_opt_int(name).map(|v| v as i64).unwrap_or(0)
}

fn sysctl_u64(name: &str) -> u64 {
    let cs = cstring(name);
    let mut v: u64 = 0;
    let mut n = std::mem::size_of::<u64>();
    let rc = unsafe {
        sysctlbyname(
            cs.as_ptr(),
            &mut v as *mut u64 as *mut c_void,
            &mut n,
            ptr::null_mut(),
            0,
        )
    };
    if rc == 0 {
        v
    } else {
        0
    }
}

fn sysctl_string(name: &str) -> String {
    let cs = cstring(name);
    let mut n: usize = 0;
    let rc = unsafe { sysctlbyname(cs.as_ptr(), ptr::null_mut(), &mut n, ptr::null_mut(), 0) };
    if rc != 0 || n == 0 {
        return String::new();
    }
    let mut buf = vec![0u8; n];
    let rc = unsafe {
        sysctlbyname(
            cs.as_ptr(),
            buf.as_mut_ptr() as *mut c_void,
            &mut n,
            ptr::null_mut(),
            0,
        )
    };
    if rc == 0 {
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        String::from_utf8_lossy(&buf[..end]).into_owned()
    } else {
        String::new()
    }
}

/// Every performance core plus half the efficiency cores. On 0-E-core chips (e.g. M5 Pro/Max: "Super" and
/// "Performance", no "Efficiency"), reserve host headroom (total / 4, clamped to [2, 4]) when total > 4 so host
/// Metal/DXMT/WindowServer/libkrun threads are not starved.
fn default_cpus() -> i64 {
    let levels = sysctl_int("hw.nperflevels");
    let mut total = 0i64;
    let mut has_efficiency = false;
    for level in 0..levels {
        let cores = sysctl_int(&format!("hw.perflevel{}.physicalcpu", level));
        let name = sysctl_string(&format!("hw.perflevel{}.name", level));
        if name == "Efficiency" {
            has_efficiency = true;
            total += cores / 2;
        } else {
            total += cores;
        }
    }
    if !has_efficiency && total > 4 {
        total - (total / 4).clamp(2, 4)
    } else {
        total
    }
}

/// MN_VM_CPUS: the vCPUs when --cpus doesn't say, 1 to the Mac's cores; anything else keeps the default, and says so.
fn environment_cpus() -> Option<i64> {
    let v = std::env::var("MN_VM_CPUS").ok()?;
    if let Ok(n) = v.parse::<i64>() {
        if n >= 1 && n <= sysctl_int("hw.physicalcpu") {
            return Some(n);
        }
    }
    eprintln!(
        "macneutron-vm: MN_VM_CPUS={} isn't a core count, {} instead",
        v,
        default_cpus()
    );
    None
}

/// Half of host physical RAM rounded to the nearest GiB in MiB, clamped to [4096, 16384].
fn auto_ram_mib(mem_bytes: u64) -> u32 {
    let half_mib = mem_bytes >> 21;
    let rounded = ((half_mib + 512) / 1024) * 1024;
    rounded.clamp(4096, 16384) as u32
}

/// MN_VM_RAM_MIB: guest RAM in MiB when --ram-mib doesn't say; anything invalid keeps auto_ram_mib.
fn environment_ram_mib() -> Option<u32> {
    let v = std::env::var("MN_VM_RAM_MIB").ok()?;
    if v.is_empty() {
        return None;
    }
    if let Ok(n) = v.parse::<u32>() {
        if n >= 512 {
            return Some(n);
        }
    }
    eprintln!(
        "macneutron-vm: MN_VM_RAM_MIB={} isn't a MiB count, {} instead",
        v,
        auto_ram_mib(sysctl_u64("hw.memsize"))
    );
    None
}

/// Refuse to boot inside a nested macOS VM or on a host without Hypervisor.framework support.
fn check_hypervisor() {
    let hv_vmm_present = sysctl_opt_int("kern.hv_vmm_present");
    let hv_support = sysctl_opt_int("kern.hv_support");
    let hw_model = sysctl_string("hw.model");
    let is_virtual_mac = hw_model.to_ascii_lowercase().starts_with("virtualmac");
    let is_pv_gpu = appkit::gpu_is_paravirtual();
    if hv_vmm_present == Some(1) || is_virtual_mac || hv_support == Some(0) || is_pv_gpu {
        let gpu = appkit::gpu_model_name().unwrap_or_else(|| "none".to_string());
        let fmt_opt = |o: Option<i32>| {
            o.map(|v| v.to_string())
                .unwrap_or_else(|| "none".to_string())
        };
        fail(
            70,
            &format!(
                "macneutron-vm: hypervisor unavailable or running inside a virtual machine \
                 (kern.hv_vmm_present={} kern.hv_support={} hw.model={} gpu={})",
                fmt_opt(hv_vmm_present),
                fmt_opt(hv_support),
                hw_model,
                gpu
            ),
        );
    }
}

static SUPERVISED_CHILD_PID: AtomicI32 = AtomicI32::new(0);

extern "C" fn forward_signal(sig: c_int) {
    let pid = SUPERVISED_CHILD_PID.load(Ordering::Relaxed);
    if pid > 0 {
        unsafe { kill(pid, sig) };
    }
}

/// Supervises the VM child via kqueue(EVFILT_PROC, NOTE_EXIT | NOTE_EXIT_DETAIL) so Jetsam kills
/// (NOTE_EXIT_MEMORY) and peak physical footprint are captured to `<share>/traces/vm-exit` even if the child
/// dies by SIGKILL.
fn supervise(argv_raw: &[String], share: &str, ram_mib: u32) -> ! {
    const ESRCH: c_int = 3;
    let exe = std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from(&argv_raw[0]));
    let child = Command::new(&exe)
        .arg0(&argv_raw[0])
        .args(&argv_raw[1..])
        .env("MN_VM_SUPERVISED", "1")
        .spawn();
    let child_pid = match child {
        Ok(c) => c.id() as c_int,
        Err(e) => fail(
            1,
            &format!("macneutron-vm: failed to spawn supervised child: {}", e),
        ),
    };
    SUPERVISED_CHILD_PID.store(child_pid, Ordering::SeqCst);
    unsafe {
        signal(SIGTERM, forward_signal);
        signal(SIGINT, forward_signal);
        signal(SIGHUP, forward_signal);
    }
    appkit::begin_activity();

    let mut detail: u32 = 0;
    let mut child_exited = false;
    let kq = unsafe { kqueue() };
    if kq >= 0 {
        let kev = Kevent {
            ident: child_pid as usize,
            filter: EVFILT_PROC,
            flags: EV_ADD | EV_ONESHOT,
            fflags: NOTE_EXIT | NOTE_EXIT_DETAIL,
            data: 0,
            udata: ptr::null_mut(),
        };
        let mut reg;
        loop {
            reg = unsafe { kevent(kq, &kev, 1, ptr::null_mut(), 0, ptr::null()) };
            if reg >= 0 || errno() != EINTR {
                break;
            }
        }
        if reg == 0 {
            let mut out: Kevent = unsafe { std::mem::zeroed() };
            loop {
                let n = unsafe { kevent(kq, ptr::null(), 0, &mut out, 1, ptr::null()) };
                if n > 0 {
                    if (out.flags & EV_ERROR) == 0 {
                        detail = out.data as u32;
                    }
                    child_exited = true;
                    break;
                }
                if n < 0 && errno() == EINTR {
                    continue;
                }
                break;
            }
        } else if errno() == ESRCH {
            child_exited = true;
        }
        unsafe { close(kq) };
    }

    let killed_for_memory = (detail & NOTE_EXIT_MEMORY) != 0;
    let peak_footprint_bytes: Option<u64> = if child_exited {
        let mut rusage: RusageInfoV4 = unsafe { std::mem::zeroed() };
        if unsafe { proc_pid_rusage(child_pid, RUSAGE_INFO_V4, &mut rusage) } == 0
            && rusage.ri_lifetime_max_phys_footprint > 0
        {
            Some(rusage.ri_lifetime_max_phys_footprint)
        } else {
            None
        }
    } else {
        None
    };
    let host_pressure = sysctl_int("kern.memorystatus_vm_pressure_level");

    let mut raw_status: c_int = 0;
    let mut w;
    loop {
        w = unsafe { waitpid(child_pid, &mut raw_status, 0) };
        if w >= 0 || errno() != EINTR {
            break;
        }
    }
    SUPERVISED_CHILD_PID.store(0, Ordering::SeqCst);
    let (status, sig) = if w == child_pid {
        if (raw_status & 0x7f) == 0 {
            ((raw_status >> 8) & 0xff, 0)
        } else if (raw_status & 0x7f) != 0x7f {
            let s = raw_status & 0x7f;
            (128 + s, s)
        } else {
            (1, 0)
        }
    } else {
        (1, 0)
    };

    let traces_dir = format!("{}/traces", share);
    if std::fs::create_dir_all(&traces_dir).is_ok() {
        let exit_path = format!("{}/vm-exit", traces_dir);
        let mut body = format!(
            "status={}\nsignal={}\nexit_detail=0x{:08x}\nkilled_for_memory={}\n",
            status,
            sig,
            detail,
            if killed_for_memory { 1 } else { 0 },
        );
        if let Some(bytes) = peak_footprint_bytes {
            body.push_str(&format!("peak_footprint_bytes={}\n", bytes));
        }
        body.push_str(&format!(
            "vm_ram_mib={}\nhost_pressure={}\n",
            ram_mib, host_pressure
        ));
        let _ = std::fs::write(exit_path, body);
    }

    unsafe { _exit(status) }
}

fn start_memory_diagnostics() {
    std::thread::spawn(|| loop {
        let (footprint, rss, compressed) = appkit::task_memory_info().unwrap_or((0, 0, 0));
        let (_, metal_alloc, metal_rec) = if mn_metal_host::wm::invoke::is_metal_device_active() {
            appkit::metal_memory_info().unwrap_or_else(|| (String::new(), 0, 0))
        } else {
            (String::new(), 0, 0)
        };
        let pressure = sysctl_int("kern.memorystatus_vm_pressure_level");
        let to_mib = |b: u64| b / (1024 * 1024);
        eprintln!(
            "[mem] footprint={}MiB rss={}MiB compressed={}MiB metal_alloc={}MiB/{}MiB pressure={}",
            to_mib(footprint),
            to_mib(rss),
            to_mib(compressed),
            to_mib(metal_alloc),
            to_mib(metal_rec),
            pressure
        );
        std::thread::sleep(std::time::Duration::from_secs(10));
    });
}

fn check(r: KrunResult, what: &str) {
    if r != KRUN_RESULT_SUCCESS {
        let name = unsafe { CStr::from_ptr(krun_result_name_cstr(r)) };
        fail(1, &format!("{}: {}", what, name.to_string_lossy()));
    }
}

fn made<T>(handle: *mut T, err: *mut *mut KrunError, what: &str) -> *mut T {
    if !err.is_null() {
        let e = unsafe { *err };
        if !e.is_null() {
            let r = unsafe { krun_error_result(e) };
            check(r, what);
        }
    }
    if handle.is_null() {
        fail(1, &format!("{}: no handle", what));
    }
    handle
}

fn flag_present(args: &[String], flag: &str) -> bool {
    args.iter().any(|a| a == flag)
}

/// Marks every open descriptor close-on-exec before a child is spawned, as Swift's `Process` gave its children none of
/// the host's. Rust's `Command` closes only close-on-exec descriptors, so gvproxy and mn-steam-host would otherwise
/// inherit the state disk's and the TPM's locks (raw `open`s here and in tpm.c), hold them after this process exits,
/// and the next VM would find its state "in use". This process never execs itself, so nothing here needs them across one.
fn no_inherited_fds() {
    match std::fs::read_dir("/dev/fd") {
        Ok(entries) => {
            for entry in entries.flatten() {
                if let Some(fd) = entry
                    .file_name()
                    .to_str()
                    .and_then(|s| s.parse::<c_int>().ok())
                {
                    if fd >= 3 {
                        // SAFETY: F_SETFD on a descriptor that isn't open fails with EBADF and changes nothing.
                        unsafe { fcntl(fd, F_SETFD, FD_CLOEXEC) };
                    }
                }
            }
        }
        Err(_) => {
            let limit = unsafe { getdtablesize() }.min(4096);
            for fd in 3..limit {
                // SAFETY: F_SETFD on a descriptor that isn't open fails with EBADF and changes nothing.
                unsafe { fcntl(fd, F_SETFD, FD_CLOEXEC) };
            }
        }
    }
}

fn raise_file_limit() {
    let mut rl = Rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    if unsafe { getrlimit(RLIMIT_NOFILE, &mut rl) } != 0 {
        return;
    }
    let per_proc = sysctl_opt_int("kern.maxfilesperproc")
        .filter(|&v| v > 0)
        .map(|v| v as u64)
        .unwrap_or(10240);
    let target = if rl.rlim_max == RLIM_INFINITY {
        per_proc
    } else {
        rl.rlim_max.min(per_proc)
    };
    if rl.rlim_cur < target {
        let next = Rlimit {
            rlim_cur: target,
            rlim_max: rl.rlim_max,
        };
        if unsafe { setrlimit(RLIMIT_NOFILE, &next) } == 0 {
            eprintln!(
                "macneutron-vm: file descriptors: soft limit {} -> {}",
                rl.rlim_cur, target
            );
        } else {
            let fallback = 10240u64.min(if rl.rlim_max == RLIM_INFINITY {
                10240
            } else {
                rl.rlim_max
            });
            if fallback > rl.rlim_cur && fallback != target {
                let fb_next = Rlimit {
                    rlim_cur: fallback,
                    rlim_max: rl.rlim_max,
                };
                if unsafe { setrlimit(RLIMIT_NOFILE, &fb_next) } == 0 {
                    eprintln!(
                        "macneutron-vm: file descriptors: soft limit {} -> {}",
                        rl.rlim_cur, fallback
                    );
                }
            }
        }
    }
}

fn vm_root_dir(exe: &Path) -> PathBuf {
    let resolved = std::fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
    if let Some(macos) = resolved.parent() {
        if macos.file_name().and_then(|n| n.to_str()) == Some("MacOS") {
            if let Some(contents) = macos.parent() {
                if contents.file_name().and_then(|n| n.to_str()) == Some("Contents") {
                    if let Some(app) = contents.parent() {
                        if app
                            .file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n.ends_with(".app"))
                        {
                            if let Some(root) = app.parent() {
                                return if root.as_os_str().is_empty() {
                                    PathBuf::from(".")
                                } else {
                                    root.to_path_buf()
                                };
                            }
                        }
                    }
                }
            }
        }
        return if macos.as_os_str().is_empty() {
            PathBuf::from(".")
        } else {
            macos.to_path_buf()
        };
    }
    PathBuf::from(".")
}

static CLOCK_FD: AtomicI32 = AtomicI32::new(-1);

unsafe extern "C" fn send_host_clock(_ctx: *mut c_void) {
    let fd = CLOCK_FD.load(Ordering::Relaxed);
    if fd < 0 {
        return;
    }
    let mut ts = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    if unsafe { clock_gettime(CLOCK_REALTIME, &mut ts) } != 0 || ts.tv_sec < 0 || ts.tv_nsec < 0 {
        return;
    }
    let ns = (ts.tv_sec as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(ts.tv_nsec as u64);
    let mut buf = [0u8; 48];
    let mut cur = std::io::Cursor::new(&mut buf[..]);
    if writeln!(cur, "time {}", ns).is_ok() {
        let len = cur.position() as usize;
        let _ = unsafe { write(fd, buf.as_ptr() as *const c_void, len) };
    }
}

unsafe extern "C" fn on_focus_change(active: c_int, _ctx: *mut c_void) {
    audio::set_focus_active(active != 0);
    gamepad::set_paused(active == 0);
}

static GAMEPAD_ACTIVE: AtomicBool = AtomicBool::new(false);

fn shutdown_gamepad() {
    if GAMEPAD_ACTIVE.swap(false, Ordering::SeqCst) {
        gamepad::shutdown();
    }
}

/// The user's temporary folder with its trailing slash, as Swift's `NSTemporaryDirectory()` gave it: Darwin's
/// `_CS_DARWIN_USER_TEMP_DIR` (Foundation's own source for it), `/tmp/` when that has no answer.
fn temp_dir() -> String {
    const CS_DARWIN_USER_TEMP_DIR: c_int = 65537;
    let mut buf = [0u8; 1024];
    // SAFETY: confstr writes at most `buf.len()` bytes, NUL included, and returns the length it needed.
    let n = unsafe { confstr(CS_DARWIN_USER_TEMP_DIR, buf.as_mut_ptr().cast(), buf.len()) };
    if n == 0 || n > buf.len() {
        return "/tmp/".into();
    }
    let mut dir = String::from_utf8_lossy(&buf[..n - 1]).into_owned();
    if !dir.ends_with('/') {
        dir.push('/');
    }
    dir
}

fn main() {
    mn_d3d_host::keep_ffi_exports();
    let argv_raw: Vec<String> = std::env::args().collect();
    let metal_test_ops = flag_present(&argv_raw, "--metal-test-ops");
    let print_cpus = flag_present(&argv_raw, "--print-cpus");
    let print_cmdline = flag_present(&argv_raw, "--print-cmdline");
    let argv: Vec<String> = argv_raw
        .iter()
        .filter(|a| !["--metal-test-ops", "--print-cpus", "--print-cmdline"].contains(&a.as_str()))
        .cloned()
        .collect();

    // Options are (flag, value) pairs starting at index 1; the last flag without a value is dropped, as in Swift.
    let mut opts: HashMap<String, String> = HashMap::new();
    let mut i = 1usize;
    while i + 1 < argv.len() {
        opts.insert(argv[i].clone(), argv[i + 1].clone());
        i += 2;
    }

    let cpus = opts
        .get("--cpus")
        .and_then(|s| s.parse::<i64>().ok())
        .or_else(environment_cpus)
        .unwrap_or_else(default_cpus);
    if print_cpus {
        println!("{}", cpus);
        unsafe { _exit(0) }
    }

    let images = match opts.get("--images") {
        Some(v) => v.clone(),
        None => fail(
            64,
            "usage: macneutron-vm --images <dir> --share <dir> [--cpus N] [--ram-mib M] [--console <file>] [--timeout <s>]",
        ),
    };
    let share = match opts.get("--share") {
        Some(v) => v.clone(),
        None => fail(
            64,
            "usage: macneutron-vm --images <dir> --share <dir> [--cpus N] [--ram-mib M] [--console <file>] [--timeout <s>]",
        ),
    };
    let ram_mib: u32 = opts
        .get("--ram-mib")
        .and_then(|s| s.parse::<u32>().ok())
        .or_else(environment_ram_mib)
        .unwrap_or_else(|| auto_ram_mib(sysctl_u64("hw.memsize")));
    let console = opts
        .get("--console")
        .cloned()
        .unwrap_or_else(|| format!("{}/console.log", share));
    let timeout: i64 = opts
        .get("--timeout")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);
    let steam_appid = opts.get("--steam-appid").cloned();
    let steam_map = opts.get("--steam-map").cloned().unwrap_or_else(|| {
        let home = std::env::var("HOME").unwrap_or_default();
        format!(
            "{}/Library/Application Support/Steam/steamapps/common=/mnt/games",
            home
        )
    });

    let path = |n: &str| format!("{}/{}", images, n);
    let state = opts.get("--state").cloned().unwrap_or_else(|| {
        // <images>/../state/default.img
        let parent = std::path::Path::new(&images)
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| std::path::PathBuf::from("/"));
        parent
            .join("state/default.img")
            .to_string_lossy()
            .into_owned()
    });
    let exe_path = std::env::current_exe().unwrap_or_else(|_| PathBuf::from(&argv_raw[0]));
    let root_dir = vm_root_dir(&exe_path);
    let exe_dir = root_dir.to_string_lossy().into_owned();

    for f in [
        "vmlinuz",
        "initramfs.img",
        "cmdline.txt",
        "base.erofs",
        "x86-64-rootfs.erofs",
        "wine.erofs",
    ]
    .iter()
    .map(|n| path(n))
    .chain(std::iter::once(state.clone()))
    {
        if unsafe { access(cstring(&f).as_ptr(), R_OK) } != 0 {
            fail(2, &format!("missing image: {}", f));
        }
    }

    // MN_VM_CMDLINE_EXTRA: tick and RCU parameters appended to the images' command line, for measuring. Allowlisted
    // whole, and refused whole (the kernel takes a parameter's last value, so lockdown=, module.sig_enforce= or init=
    // must never get in).
    let cmdline_extra: String = {
        match std::env::var("MN_VM_CMDLINE_EXTRA") {
            Ok(v) if !v.is_empty() => {
                let allowed = [
                    "nohz_full=",
                    "rcu_nocbs=",
                    "nohz=",
                    "skew_tick=",
                    "irqaffinity=",
                ];
                let words: Vec<&str> = v.split(' ').collect();
                let ok = words.iter().all(|w| {
                    allowed.iter().any(|a| w.starts_with(a))
                        && w.chars().all(|c| {
                            c.is_ascii() && (c.is_ascii_alphanumeric() || "=_,-".contains(c))
                        })
                });
                if ok {
                    format!(" {}", words.join(" "))
                } else {
                    eprintln!(
                        "macneutron-vm: MN_VM_CMDLINE_EXTRA={} refused: only {}",
                        v,
                        allowed.join(" ")
                    );
                    String::new()
                }
            }
            _ => String::new(),
        }
    };
    let iommu_enabled = std::env::var("MN_VM_IOMMU").as_deref() != Ok("0");
    let mut cmdline = format!(
        "{}{}",
        std::fs::read_to_string(path("cmdline.txt"))
            .map(|s| s.trim().to_string())
            .unwrap_or_default(),
        cmdline_extra
    );
    if iommu_enabled
        && !cmdline
            .split_whitespace()
            .any(|w| w.starts_with("iommu.passthrough="))
    {
        if !cmdline.is_empty() {
            cmdline.push(' ');
        }
        cmdline.push_str("iommu.passthrough=0");
    }
    if print_cmdline {
        println!("{}", cmdline);
        unsafe { _exit(0) }
    }

    if std::env::var("MN_VM_SUPERVISED").as_deref() != Ok("1") {
        supervise(&argv_raw, &share, ram_mib);
    }
    // Supervised VM child must hold the `LatencyCritical` activity assertion before spawning
    // background threads (`audio::listen`, `mn_executor_start`, `gamepad::init`,
    // `start_memory_diagnostics`, `krun-vmm`) or initializing `NSApplication`.
    appkit::begin_activity();
    raise_file_limit();
    metal_cache::prepare_metal_shader_cache();
    check_hypervisor();

    // One VM per state disk: two writers would corrupt its ext4. The lock lives as long as this process.
    // O_CLOEXEC: no child inherits the lock (see `no_inherited_fds`).
    let state_lock = unsafe { open(cstring(&state).as_ptr(), O_RDWR | O_CLOEXEC) };
    if state_lock < 0 || unsafe { flock(state_lock, LOCK_EX | LOCK_NB) } != 0 {
        fail(3, &format!("{} is in use", state));
    }

    // A state disk shorter than its ext4 filesystem grows back to the filesystem's size (see the Swift comment).
    let mut superblock = [0u8; 1024];
    let got = unsafe {
        pread(
            state_lock,
            superblock.as_mut_ptr() as *mut c_void,
            1024,
            1024,
        )
    };
    if got == 1024 && superblock[56] == 0x53 && superblock[57] == 0xef {
        let le32 = |at: usize| -> u64 {
            (0..4).fold(0u64, |acc, k| {
                acc | ((superblock[at + k] as u64) << (8 * k as u64))
            })
        };
        let hi = if le32(0x60) & 0x80 != 0 {
            le32(0x150) << 32
        } else {
            0
        };
        let blocks = le32(4) | hi;
        let bytes = blocks << (10 + le32(24) as u32);
        let mut st: ffi::stat = unsafe { std::mem::zeroed() };
        if unsafe { fstat(state_lock, &mut st) } == 0 && (st.st_size as u64) < bytes {
            if unsafe { ftruncate(state_lock, bytes as i64) } != 0 {
                fail(
                    3,
                    &format!(
                        "{}: can't grow it back to its filesystem's {} bytes",
                        state, bytes
                    ),
                );
            }
            eprintln!(
                "macneutron-vm: {} was {} bytes, its filesystem {}: grown back",
                state, st.st_size, bytes
            );
        }
    }

    // MN_KRUN_LOG: libkrun log level, 0 (off) to 5 (trace); warnings and errors by default.
    let log_level: u32 = std::env::var("MN_KRUN_LOG")
        .ok()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(KRUN_LOG_LEVEL_WARN);
    let mut err: *mut KrunError = ptr::null_mut();
    check(
        unsafe { krun_init_log(-1, log_level, KRUN_LOG_STYLE_AUTO, 0, &mut err) },
        "log level",
    );

    let devices = unsafe { krun_mmio_device_manager_new() };
    let disk = |id: &str, name: &str, read_only: bool| {
        let file = if name.starts_with('/') {
            name.to_string()
        } else {
            path(name)
        };
        let mut e: *mut KrunError = ptr::null_mut();
        let d = made(
            unsafe { krun_block_device_new(kstr(id), kpath(&file), KRUN_DISK_FORMAT_RAW, &mut e) },
            &mut e,
            name,
        );
        unsafe { krun_block_device_set_read_only(d, read_only) };
        let mut e2: *mut KrunError = ptr::null_mut();
        let d2 = made(d as *mut KrunAttachDevice, &mut e2, name);
        unsafe { krun_mmio_device_manager_add(devices, d2) };
    };

    // The guest console (hvc0) goes to the console file. libkrun makes port 0 hvc0 only for a terminal, so it gets a
    // pty whose other side is copied into the file.
    let console_fd = unsafe {
        open(
            cstring(&console).as_ptr(),
            O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC,
            0o644,
        )
    };
    let mut pty_master: c_int = -1;
    let mut pty_slave: c_int = -1;
    if console_fd < 0
        || unsafe {
            openpty(
                &mut pty_master,
                &mut pty_slave,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        } != 0
    {
        let msg = unsafe { CStr::from_ptr(strerror(errno())) };
        fail(1, &format!("console: {}", msg.to_string_lossy()));
    }
    unsafe {
        fcntl(pty_master, F_SETFD, FD_CLOEXEC);
        fcntl(pty_slave, F_SETFD, FD_CLOEXEC);
    }
    std::thread::spawn(move || {
        let mut buf = [0u8; 65536];
        loop {
            let n = unsafe { read(pty_master, buf.as_mut_ptr() as *mut c_void, buf.len()) };
            if n <= 0 {
                break;
            }
            let mut off = 0usize;
            while off < n as usize {
                let w = unsafe {
                    write(
                        console_fd,
                        buf[off..].as_ptr() as *const c_void,
                        n as usize - off,
                    )
                };
                if w <= 0 {
                    return;
                }
                off += w as usize;
            }
        }
    });
    let consoles = unsafe { krun_console_device_builder() };
    let mut e: *mut KrunError = ptr::null_mut();
    check(
        unsafe { krun_console_builder_add_tty_port(consoles, kstr(""), pty_slave, &mut e) },
        "console port",
    );
    let mut clock_fds = [-1 as c_int; 2];
    let devnull_fd = unsafe { open(cstring("/dev/null").as_ptr(), O_WRONLY | O_CLOEXEC) };
    if unsafe { pipe(clock_fds.as_mut_ptr()) } != 0 || devnull_fd < 0 {
        let msg = unsafe { CStr::from_ptr(strerror(errno())) }
            .to_string_lossy()
            .into_owned();
        if devnull_fd >= 0 {
            unsafe { close(devnull_fd) };
        }
        if clock_fds[0] >= 0 {
            unsafe { close(clock_fds[0]) };
        }
        if clock_fds[1] >= 0 {
            unsafe { close(clock_fds[1]) };
        }
        fail(1, &format!("clock pipe: {}", msg));
    }
    let clock_rd = clock_fds[0];
    let clock_wr = clock_fds[1];
    unsafe {
        fcntl(clock_rd, F_SETFD, FD_CLOEXEC);
        fcntl(clock_wr, F_SETFD, FD_CLOEXEC);
        fcntl(clock_wr, F_SETNOSIGPIPE, 1);
        let flags = fcntl(clock_wr, F_GETFL, 0);
        if flags >= 0 {
            fcntl(clock_wr, F_SETFL, flags | O_NONBLOCK);
        }
    }
    let mut e: *mut KrunError = ptr::null_mut();
    let clock_res = unsafe {
        krun_console_builder_add_inout_port(
            consoles,
            kstr("mn.clock"),
            clock_rd,
            devnull_fd,
            ptr::null(),
            &mut e,
        )
    };
    unsafe {
        close(clock_rd);
        close(devnull_fd);
    }
    if clock_res != KRUN_RESULT_SUCCESS {
        unsafe { close(clock_wr) };
        check(clock_res, "clock port");
    }
    CLOCK_FD.store(clock_wr, Ordering::SeqCst);

    let gamepad_enabled = std::env::var("MN_GAMEPAD").as_deref() != Ok("0");
    let mut gamepad_pipes: Option<([c_int; 4], [c_int; 4])> = None;
    if gamepad_enabled {
        let mut host_wr = [-1 as c_int; 4];
        let mut host_rd = [-1 as c_int; 4];
        let pad_names = ["mn.pad", "mn.pad2", "mn.pad3", "mn.pad4"];
        let close_opened_pad_fds = |wr: &[c_int; 4], rd: &[c_int; 4]| {
            for &fd in wr.iter().chain(rd.iter()) {
                if fd >= 0 {
                    unsafe { close(fd) };
                }
            }
        };
        for (idx, &name) in pad_names.iter().enumerate() {
            let mut to_guest = [-1 as c_int; 2];
            let mut from_guest = [-1 as c_int; 2];
            if unsafe { pipe(to_guest.as_mut_ptr()) } != 0
                || unsafe { pipe(from_guest.as_mut_ptr()) } != 0
            {
                let msg = unsafe { CStr::from_ptr(strerror(errno())) }
                    .to_string_lossy()
                    .into_owned();
                for &fd in to_guest.iter().chain(from_guest.iter()) {
                    if fd >= 0 {
                        unsafe { close(fd) };
                    }
                }
                close_opened_pad_fds(&host_wr, &host_rd);
                fail(1, &format!("{} pipe: {}", name, msg));
            }
            unsafe {
                fcntl(to_guest[0], F_SETFD, FD_CLOEXEC);
                fcntl(to_guest[1], F_SETFD, FD_CLOEXEC);
                fcntl(from_guest[0], F_SETFD, FD_CLOEXEC);
                fcntl(from_guest[1], F_SETFD, FD_CLOEXEC);
            }
            let mut e: *mut KrunError = ptr::null_mut();
            let pad_res = unsafe {
                krun_console_builder_add_inout_port(
                    consoles,
                    kstr(name),
                    to_guest[0],
                    from_guest[1],
                    ptr::null(),
                    &mut e,
                )
            };
            unsafe {
                close(to_guest[0]);
                close(from_guest[1]);
            }
            if pad_res != KRUN_RESULT_SUCCESS {
                unsafe {
                    close(to_guest[1]);
                    close(from_guest[0]);
                }
                close_opened_pad_fds(&host_wr, &host_rd);
                check(pad_res, &format!("{} port", name));
            }
            host_wr[idx] = to_guest[1];
            host_rd[idx] = from_guest[0];
        }
        gamepad_pipes = Some((host_wr, host_rd));
    }

    let mut e: *mut KrunError = ptr::null_mut();
    let console_dev = made(
        unsafe { krun_console_builder_build(consoles, &mut e) },
        &mut e,
        "console",
    );
    unsafe { krun_mmio_device_manager_add(devices, console_dev as *mut KrunAttachDevice) };

    let efi_fw_path = path("krun-efi.fd");
    let efi_shim_path = path("shimaa64.efi");
    let efi_grub_path = path("grubaa64.efi");
    let use_efi = std::env::var("MN_DIRECT_KERNEL").as_deref() != Ok("1")
        && [
            efi_fw_path.as_str(),
            efi_shim_path.as_str(),
            efi_grub_path.as_str(),
        ]
        .iter()
        .all(|p| unsafe { access(cstring(p).as_ptr(), R_OK) } == 0);
    if use_efi {
        let esp_path = format!("{}mn-esp-{}.img", temp_dir(), unsafe { getpid() });
        if let Err(e) = esp::build_esp_image(
            Path::new(&esp_path),
            &esp::EspInputs {
                shimaa64_path: Path::new(&efi_shim_path),
                grubaa64_path: Path::new(&efi_grub_path),
                vmlinuz_path: Path::new(&path("vmlinuz")),
                initramfs_path: Path::new(&path("initramfs.img")),
                cmdline: &cmdline,
            },
        ) {
            let _ = std::fs::remove_file(&esp_path);
            fail(1, &format!("macneutron-vm: esp image: {e}"));
        }
        if let Ok(mut guard) = ESP_UNLINK_PATH.lock() {
            *guard = Some(esp_path.clone());
        }
        disk("esp", &esp_path, true);
    }

    disk("base", "base.erofs", true);
    disk("x86-64", "x86-64-rootfs.erofs", true);
    disk("wine", "wine.erofs", true);
    disk("state", &state, false);

    let mut e: *mut KrunError = ptr::null_mut();
    let share_dev = made(
        unsafe { krun_fs_device_new(kstr("share"), kpath(&share), &mut e) },
        &mut e,
        "share",
    );
    unsafe { krun_mmio_device_manager_add(devices, share_dev as *mut KrunAttachDevice) };

    // The Mac's Steam library (the map's host side), read-only as tag `games` at /mnt/games.
    let games: String = steam_map.chars().take_while(|&c| c != '=').collect();
    if unsafe { access(cstring(&games).as_ptr(), R_OK) } == 0 {
        let mut e: *mut KrunError = ptr::null_mut();
        let g = made(
            unsafe { krun_fs_device_new_read_only(kstr("games"), kpath(&games), &mut e) },
            &mut e,
            "games",
        );
        unsafe { krun_mmio_device_manager_add(devices, g as *mut KrunAttachDevice) };
    }

    let mut i = 1usize;
    while i + 1 < argv.len() {
        if argv[i] == "--user-share" {
            let share = &argv[i + 1];
            let eq = match share.find('=') {
                Some(e) => e,
                None => fail(64, &format!("--user-share <tag>=<host dir>, not {}", share)),
            };
            let tag = &share[..eq];
            let dir = &share[eq + 1..];
            if unsafe { access(cstring(dir).as_ptr(), R_OK | W_OK) } != 0 {
                fail(2, &format!("missing share: {}", dir));
            }
            let mut e: *mut KrunError = ptr::null_mut();
            let d = made(
                unsafe { krun_fs_device_new_simplified(kstr(tag), kpath(dir), &mut e) },
                &mut e,
                tag,
            );
            unsafe { krun_mmio_device_manager_add(devices, d as *mut KrunAttachDevice) };
        }
        i += 2;
    }
    let mut i = 1usize;
    while i + 1 < argv.len() {
        if argv[i] == "--ro-share" {
            let share = &argv[i + 1];
            let eq = match share.find('=') {
                Some(e) => e,
                None => fail(64, &format!("--ro-share <tag>=<host dir>, not {}", share)),
            };
            let tag = &share[..eq];
            let dir = &share[eq + 1..];
            if unsafe { access(cstring(dir).as_ptr(), R_OK) } != 0 {
                fail(2, &format!("missing share: {}", dir));
            }
            let mut e: *mut KrunError = ptr::null_mut();
            let d = made(
                unsafe { krun_fs_device_new_read_only(kstr(tag), kpath(dir), &mut e) },
                &mut e,
                tag,
            );
            unsafe { krun_mmio_device_manager_add(devices, d as *mut KrunAttachDevice) };
        }
        i += 2;
    }

    let mut e: *mut KrunError = ptr::null_mut();
    let rng = made(unsafe { krun_rng_device_new(&mut e) }, &mut e, "rng");
    unsafe { krun_mmio_device_manager_add(devices, rng as *mut KrunAttachDevice) };

    // Free page reporting gives the guest's freed memory back to macOS: Replace swaps reported pages for fresh memory.
    let mut e: *mut KrunError = ptr::null_mut();
    let balloon = made(
        unsafe { krun_balloon_device_new(&mut e) },
        &mut e,
        "balloon",
    );
    unsafe {
        krun_balloon_device_set_free_page_reporting_mode(
            balloon,
            KRUN_FREE_PAGE_REPORTING_MODE_REPLACE,
        )
    };
    unsafe { krun_mmio_device_manager_add(devices, balloon as *mut KrunAttachDevice) };

    // The Metal transport: winemetal.so beside our stand-ins for Wine's libraries (vm/metal/wm).
    let metal_host = root_dir.join("metal-host").to_string_lossy().into_owned();
    let wm_loaded =
        unsafe { mn_metal_host::wm::loader::mn_wm_load(cstring(&metal_host).as_ptr()) } == 0;
    if !wm_loaded {
        eprintln!(
            "macneutron-vm: no winemetal.so in {}: Metal calls are refused",
            metal_host
        );
    }
    // Direct3D forwarding: native DXMT beside macneutron-vm, loaded by the first Direct3D record.
    let dxmt_dir = root_dir.join("dxmt");
    unsafe { mn_d3d_set_dir(cstring(&dxmt_dir.to_string_lossy()).as_ptr()) };
    let _ = std::fs::create_dir_all(format!("{}/traces", share));
    if std::env::var("DXMT_LOG_LEVEL").as_deref() != Ok("none") {
        unsafe {
            setenv(
                cstring("DXMT_LOG_PATH").as_ptr(),
                cstring(&format!("{}/traces", share)).as_ptr(),
                0,
            )
        };
    }
    if let Ok(state) = std::env::var("MN_D3D_STATE") {
        let _ = std::fs::create_dir_all(format!("{}/pipelines", state));
        let _ = Command::new("/usr/bin/tmutil")
            .args(["addexclusion", &state])
            .output();
        unsafe {
            setenv(
                cstring("DXMT_SHADER_CACHE_PATH").as_ptr(),
                cstring(&format!("{}/", state)).as_ptr(),
                0,
            )
        };
        if std::env::var("MACNEUTRON_PRECACHE").as_deref() != Ok("0") {
            unsafe {
                setenv(
                    cstring("DXMT_PIPELINE_RECORD").as_ptr(),
                    cstring(&format!("{}/pipelines", state)).as_ptr(),
                    0,
                )
            };
        }
    }
    if std::env::var("MACNEUTRON_VM_D3D_TRACE").as_deref() == Ok("1") {
        unsafe { mn_d3d_set_trace(cstring(&format!("{}/traces/d3d-host.txt", share)).as_ptr()) };
    }

    let vm_hooks: *const mn_metal_host::executor::MnExecutorHooks =
        ptr::addr_of!(mn_vm_hooks).cast();
    unsafe {
        if wm_loaded && metal_test_ops {
            mn_metal_host::executor::mn_executor_start(Some(mn_vm_dispatch_test), vm_hooks);
        } else if wm_loaded {
            mn_metal_host::executor::mn_executor_start(Some(mn_vm_dispatch), vm_hooks);
        } else if metal_test_ops {
            mn_metal_host::executor::mn_executor_start(
                Some(mn_metal_host::testops::mn_testops),
                ptr::null(),
            );
        } else {
            mn_metal_host::executor::mn_executor_start(None, ptr::null());
        }
    }
    // Drained rings: a guest flush, a store to its process's trap blob, runs the ring on that vCPU.
    unsafe {
        krun_set_trap_handler(
            Some(mn_metal_host::executor::mn_executor_trap),
            ptr::null_mut(),
        )
    };
    unsafe { krun_set_iommu_enabled(iommu_enabled) };

    let mut e: *mut KrunError = ptr::null_mut();
    let gpu = made(
        unsafe { krun_gpu_device_without_display(8usize << 30) },
        &mut e,
        "gpu",
    );
    unsafe { krun_mmio_device_manager_add(devices, gpu as *mut KrunAttachDevice) };

    // The keyboard and mouse: virtio-input, fed by the game window, replayed by the guest's agent.
    let Some(backend) = input::init_backend(&cstring(&share), &INPUT_HOST_FNS) else {
        fail(1, "macneutron-vm: input backend failed");
    };
    let mut e: *mut KrunError = ptr::null_mut();
    let input_dev = made(
        unsafe { krun_input_device_new(backend.cast()) },
        &mut e,
        "input",
    );
    unsafe { krun_mmio_device_manager_add(devices, input_dev as *mut KrunAttachDevice) };

    if timeout > 0 {
        // A guest that never powers off, or a keychain that waits on a dialog, must not hold the host and state.img's
        // lock forever.
        let console = console.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(timeout as u64));
            eprintln!(
                "timeout: the guest still runs after {} s, see {}",
                timeout, console
            );
            unsafe { _exit(4) }
        });
    }

    if let Some(dir) = opts.get("--tpm").cloned() {
        if tpm::start(&cstring(&dir)) != 0 {
            fail(7, &format!("the TPM in {} did not start", dir));
        }
        let b = tpm::backend();
        let mut e: *mut KrunError = ptr::null_mut();
        let tpm_dev = made(
            unsafe {
                krun_tpm_device_new(
                    (&b as *const tpm::KrunTpmBackend).cast(),
                    std::mem::size_of::<tpm::KrunTpmBackend>(),
                    &mut e,
                )
            },
            &mut e,
            "TPM",
        );
        unsafe { krun_mmio_device_manager_add(devices, tpm_dev as *mut KrunAttachDevice) };
    }

    // The guest reaches the host over vsock: its sound (MN_AUDIO_PORT) and, for a game, Steam (5101).
    let mut e: *mut KrunError = ptr::null_mut();
    let vsock = made(
        unsafe { krun_vsock_device_new(3, 0, &mut e) },
        &mut e,
        "vsock device",
    );
    let audio_sock = temp_dir() + &format!("mn-audio-{}.sock", unsafe { getpid() });
    if audio::listen(&cstring(&audio_sock)) == 0 {
        unsafe { krun_vsock_device_add_unix_port(vsock, MN_AUDIO_PORT, kpath(&audio_sock), false) };
    } else {
        let msg = unsafe { CStr::from_ptr(strerror(errno())) };
        eprintln!("macneutron-vm: no sound ({})", msg.to_string_lossy());
    }

    // Steam forwarding: mn-steam-host serves the guest's lsteamclient calls against the Mac's Steam.
    let steam_host_pid = AtomicI32::new(0);
    if let Some(appid) = steam_appid {
        let sock = temp_dir() + &format!("mn-steam-{}.sock", unsafe { getpid() });
        unsafe { unlink(cstring(&sock).as_ptr()) };
        let host_bin = format!(
            "{}/steam-forward/host/mn-steam-host.app/Contents/MacOS/mn-steam-host",
            exe_dir
        );
        no_inherited_fds();
        let child = Command::new(&host_bin)
            .env_remove("STEAM_DYLD_INSERT_LIBRARIES")
            .env_remove("MACNEUTRON_OVERLAY_SHIM")
            .args([
                "--socket",
                &sock,
                "--appid",
                &appid,
                "--map",
                &steam_map,
                "--parent",
                &unsafe { getpid() }.to_string(),
            ])
            .spawn();
        match child {
            Ok(c) => steam_host_pid.store(c.id() as i32, Ordering::SeqCst),
            Err(e) => fail(5, &format!("mn-steam-host: {}", e)),
        }
        let pid = steam_host_pid.load(Ordering::SeqCst);
        // atexit equivalent: kill the Steam host when this process ends (in case _exit paths are taken).
        register_atexit_kill(pid);
        let mut waited = 0;
        while unsafe { access(cstring(&sock).as_ptr(), F_OK) } != 0 {
            if waited >= 50 || !is_running(pid) {
                fail(5, "mn-steam-host did not start");
            }
            unsafe { usleep(100_000) };
            waited += 1;
        }
        unsafe { krun_vsock_device_add_unix_port(vsock, STEAM_VSOCK_PORT, kpath(&sock), false) };
    }
    let mut e: *mut KrunError = ptr::null_mut();
    let vsock2 = made(vsock as *mut ffi::KrunAttachDevice, &mut e, "vsock");
    unsafe { krun_mmio_device_manager_add(devices, vsock2) };

    // Network: gvproxy answers the guest's frames with the Mac's own sockets, over a unixgram socket in vfkit's framing.
    if unsafe { access(cstring(&format!("{}/gvproxy", exe_dir)).as_ptr(), X_OK) } == 0 {
        let sock = temp_dir() + &format!("mn-net-{}.sock", unsafe { getpid() });
        unsafe { unlink(cstring(&sock).as_ptr()) };
        let script =
            "\"$0\" -listen-vfkit \"unixgram://$1\" -ssh-port -1 -log-file \"$1.log\" & g=$!\n\
             while kill -0 \"$2\" 2>/dev/null && kill -0 $g 2>/dev/null; do sleep 1; done\n\
             kill $g 2>/dev/null; rm -f \"$1\" \"$1.log\"\n";
        no_inherited_fds();
        let child = Command::new("/bin/sh")
            .args([
                "-c",
                script,
                &format!("{}/gvproxy", exe_dir),
                &sock,
                &unsafe { getpid() }.to_string(),
            ])
            .spawn();
        let pid = match child {
            Ok(c) => c.id() as i32,
            Err(e) => fail(6, &format!("gvproxy: {}", e)),
        };
        let mut waited = 0;
        while unsafe { access(cstring(&sock).as_ptr(), F_OK) } != 0 {
            if waited >= 50 || !is_running(pid) {
                fail(6, &format!("gvproxy did not start, see {}.log", sock));
            }
            unsafe { usleep(100_000) };
            waited += 1;
        }
        let mac: [u8; 6] = [0x5a, 0x94, 0xef, 0xe4, 0x0c, 0xee];
        let mut e: *mut KrunError = ptr::null_mut();
        let net = unsafe {
            krun_net_device_new_unixgram_path(
                kstr("net0"),
                kpath(&sock),
                mac.as_ptr(),
                0,
                KRUN_NET_FLAGS_VFKIT,
                &mut e,
            )
        };
        let net = made(net, &mut e, "network");
        unsafe { krun_mmio_device_manager_add(devices, net as *mut KrunAttachDevice) };
    }

    let mut e: *mut KrunError = ptr::null_mut();
    let payload = if use_efi {
        made(
            unsafe { krun_payload_load_firmware(kpath(&efi_fw_path), kstr(&cmdline), &mut e) },
            &mut e,
            "firmware",
        )
    } else {
        // Fedora's vmlinuz is an EFI zboot image; our libkrun's PE loader reads its header.
        made(
            unsafe {
                krun_payload_load_external(
                    kpath(&path("vmlinuz")),
                    KRUN_KERNEL_FORMAT_PE_GZ,
                    kpath(&path("initramfs.img")),
                    kstr(&cmdline),
                    &mut e,
                )
            },
            &mut e,
            "kernel",
        )
    };
    let builder = unsafe { krun_vmm_builder_new() };
    let mut e: *mut KrunError = ptr::null_mut();
    check(
        unsafe { krun_vmm_builder_vcpus(builder, cpus as u8, &mut e) },
        &format!("{} vCPUs", cpus),
    );
    let mut e: *mut KrunError = ptr::null_mut();
    check(
        unsafe { krun_vmm_builder_ram_mib(builder, ram_mib, &mut e) },
        &format!("{} MiB", ram_mib),
    );
    unsafe { krun_vmm_builder_payload(builder, payload) };
    unsafe { krun_vmm_builder_devices(builder, devices as *mut KrunDeviceManager) };
    if use_efi && std::env::var("MN_EFI_SERIAL").as_deref() == Ok("1") {
        let mut e: *mut KrunError = ptr::null_mut();
        check(
            unsafe { krun_vmm_builder_add_serial_console(builder, -1, 2, &mut e) },
            "serial console",
        );
    }
    eprintln!("macneutron-vm: {} vCPUs, {} MiB", cpus, ram_mib);
    let mut e: *mut KrunError = ptr::null_mut();
    let vmm = made(
        unsafe { krun_vmm_builder_build(builder, &mut e) },
        &mut e,
        "build the VM",
    );
    // libkrun's Block::new has already opened the ESP image fd; unlink the temp file now.
    unlink_esp_if_present();

    start_memory_diagnostics();

    if let Some((wr, rd)) = gamepad_pipes {
        if gamepad::init(&wr, &rd) == 0 {
            GAMEPAD_ACTIVE.store(true, Ordering::SeqCst);
        } else {
            eprintln!("macneutron-vm: gamepad bridge failed to initialize");
        }
    }

    // The VM runs off the main thread; the main thread runs AppKit (the game window and Metal share its run loop).
    let vmm_addr = vmm as usize;
    std::thread::Builder::new()
        .name("krun-vmm".into())
        .stack_size(16 << 20)
        .spawn(move || {
            unsafe { pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0) };
            let mut e: *mut KrunError = ptr::null_mut();
            let r = unsafe { krun_vmm_run_and_exit(vmm_addr as *mut KrunVmm, &mut e) };
            shutdown_gamepad();
            if r != KRUN_RESULT_SUCCESS {
                if !e.is_null() {
                    let er = unsafe { krun_error_result(e) };
                    check(er, "run the VM");
                }
                check(r, "run the VM");
            }
            // exit, not _exit: atexit runs, which is what flushes an instrumented PGO profile (a training run's whole point)
            // and what the Swift host's exit(0) did.
            unsafe { exit(0) }
        })
        .unwrap_or_else(|e| fail(1, &format!("krun-vmm thread: {}", e)));

    // The activity (AppKit shim) lasts as long as the VM, and the run loop keeps the main thread alive.
    appkit::register_wake_callback(Some(send_host_clock), ptr::null_mut());
    appkit::register_focus_callback(Some(on_focus_change), ptr::null_mut());
    appkit::run_appkit_main_loop();
    shutdown_gamepad();
}

/// Non-blocking liveness check for a spawned child (its pid): mirrors Swift's `Process.isRunning`.
fn is_running(pid: i32) -> bool {
    unsafe { kill(pid, 0) == 0 }
}

/// The Steam host's pid, read by the atexit handler the Swift host installs with `atexit { kill(pid, SIGTERM) }`. Rust
/// has no closure-capturing atexit, so the pid lives in a static the handler reads.
static STEAM_HOST_PID: AtomicI32 = AtomicI32::new(0);

extern "C" fn kill_steam_host_at_exit() {
    let pid = STEAM_HOST_PID.load(Ordering::SeqCst);
    if pid > 0 {
        unsafe { kill(pid, SIGTERM) };
    }
}

/// atexit(kill(SIGTERM)) for the Steam host: registered once when it starts.
fn register_atexit_kill(pid: i32) {
    STEAM_HOST_PID.store(pid, Ordering::SeqCst);
    unsafe { atexit(kill_steam_host_at_exit) };
}
