use std::ffi::{c_char, c_int, c_uint, c_void, CStr, CString};
use std::mem::size_of;
use std::os::fd::{FromRawFd, OwnedFd};
use std::path::Path;
use std::ptr;
use std::sync::Arc;
use std::time::Duration;

use mn_steam_host::{serve_connection, LowPool, MnCallDesc, MnRegLog, TEMP_PATH_BUFFER_LENGTH};

type EntryFn = unsafe extern "C" fn(*mut c_void) -> u32;

unsafe extern "C" {
    static mn_calls: MnCallDesc;
    static mn_calls_wow64: MnCallDesc;
    static mn_ncalls: c_uint;

    fn mn_stub_set_map(host: *const c_char, guest: *const c_char);
    fn mn_stub_set_reg_log(log: *mut MnRegLog);
}

#[derive(Clone, Copy)]
struct UnixCalls {
    funcs: *const EntryFn,
    wow64_funcs: Option<*const EntryFn>,
}

// SAFETY: `__wine_unix_call_funcs` and `__wine_unix_call_wow64_funcs` are immutable static tables inside `dlopen`ed `lsteamclient.so`.
unsafe impl Send for UnixCalls {}
// SAFETY: `__wine_unix_call_funcs` and `__wine_unix_call_wow64_funcs` are immutable static tables inside `dlopen`ed `lsteamclient.so`.
unsafe impl Sync for UnixCalls {}

impl UnixCalls {
    fn table(self, wow64: bool) -> *const EntryFn {
        if wow64 {
            self.wow64_funcs.unwrap_or(self.funcs)
        } else {
            self.funcs
        }
    }
}

#[derive(Clone, Copy)]
struct SendPtr(*mut u8);

// SAFETY: `tmppath` is a leaked static-lifetime buffer passed to `steamclient_init`.
unsafe impl Send for SendPtr {}
// SAFETY: `tmppath` is a leaked static-lifetime buffer passed to `steamclient_init`.
unsafe impl Sync for SendPtr {}

impl SendPtr {
    fn as_ptr(self) -> *mut u8 {
        self.0
    }
}

fn reg_log_setter(log: *mut MnRegLog) {
    // SAFETY: `mn_stub_set_reg_log` sets the calling thread's thread-local log pointer.
    unsafe {
        mn_stub_set_reg_log(log);
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut sock: Option<&str> = None;
    let mut appid: Option<&str> = None;
    let mut map: Option<&str> = None;
    let mut client_dir_arg: Option<&str> = None;
    let mut parent_arg: Option<&str> = None;

    let mut i = 1usize;
    while i + 1 < args.len() {
        match args[i].as_str() {
            "--socket" => sock = Some(&args[i + 1]),
            "--appid" => appid = Some(&args[i + 1]),
            "--map" => map = Some(&args[i + 1]),
            "--client-dir" => client_dir_arg = Some(&args[i + 1]),
            "--parent" => parent_arg = Some(&args[i + 1]),
            other => {
                eprintln!("mn-steam-host: unknown option {other}");
                std::process::exit(2);
            }
        }
        i += 2;
    }

    let map_split = map.and_then(|m| m.split_once('='));
    let (Some(sock), Some(appid), Some((host_root, guest_root))) = (sock, appid, map_split) else {
        eprintln!(
            "usage: mn-steam-host --socket <path> --appid <id> --map <host dir>=<guest dir> [--client-dir <dir>]"
        );
        std::process::exit(2);
    };
    if !(args.len() - 1).is_multiple_of(2) {
        eprintln!(
            "usage: mn-steam-host --socket <path> --appid <id> --map <host dir>=<guest dir> [--client-dir <dir>]"
        );
        std::process::exit(2);
    }

    let Ok(host_c) = CString::new(host_root) else {
        eprintln!("mn-steam-host: invalid --map host path");
        std::process::exit(2);
    };
    let Ok(guest_c) = CString::new(guest_root) else {
        eprintln!("mn-steam-host: invalid --map guest path");
        std::process::exit(2);
    };
    // SAFETY: Both `CString` pointers are valid NUL-terminated strings for the duration of the call.
    unsafe {
        mn_stub_set_map(host_c.as_ptr(), guest_c.as_ptr());
    }

    let client_dir = match client_dir_arg {
        Some(dir) => dir.to_owned(),
        None => {
            let home = std::env::var("HOME").unwrap_or_default();
            format!("{home}/Library/Application Support/Steam/Steam.AppBundle/Steam/Contents/MacOS")
        }
    };
    if std::fs::metadata(Path::new(&client_dir).join("steamclient.dylib")).is_err() {
        eprintln!("mn-steam-host: no steamclient.dylib in {client_dir}");
        std::process::exit(3);
    }
    std::env::set_var("STEAM_COMPAT_CLIENT_INSTALL_PATH", &client_dir);
    std::env::set_var("SteamAppId", appid);
    std::env::set_var("SteamGameId", appid);

    let Ok(exe) = std::env::current_exe() else {
        std::process::exit(4);
    };
    let Some(exe_dir) = exe.parent() else {
        std::process::exit(4);
    };
    let lib_path = exe_dir.join("lsteamclient.so");
    let lib_str = lib_path.to_string_lossy();
    let Ok(lib_c) = CString::new(lib_str.as_ref()) else {
        std::process::exit(4);
    };

    // SAFETY: `lib_c` is a valid C string path to `lsteamclient.so`, loaded once at startup.
    let handle = unsafe { libc::dlopen(lib_c.as_ptr(), libc::RTLD_NOW) };
    let funcs_sym = if handle.is_null() {
        ptr::null_mut()
    } else {
        // SAFETY: `handle` is a valid `dlopen` handle; symbol name is NUL-terminated.
        unsafe { libc::dlsym(handle, c"__wine_unix_call_funcs".as_ptr()) }
    };
    if handle.is_null() || funcs_sym.is_null() {
        // SAFETY: `dlerror` returns a thread-local C string or null after a failed `dlopen`/`dlsym`.
        let err_ptr = unsafe { libc::dlerror() };
        let err_msg = if err_ptr.is_null() {
            "unknown error".to_owned()
        } else {
            // SAFETY: `err_ptr` is non-null and NUL-terminated per `dlerror`.
            unsafe { CStr::from_ptr(err_ptr) }
                .to_string_lossy()
                .into_owned()
        };
        eprintln!("mn-steam-host: cannot load {lib_str}: {err_msg}");
        std::process::exit(4);
    }
    // SAFETY: `handle` is valid; `__wine_unix_call_wow64_funcs` is optional.
    let wow64_sym = unsafe { libc::dlsym(handle, c"__wine_unix_call_wow64_funcs".as_ptr()) };
    let unix_calls = UnixCalls {
        funcs: funcs_sym.cast::<EntryFn>(),
        wow64_funcs: (!wow64_sym.is_null()).then_some(wow64_sym.cast::<EntryFn>()),
    };

    let (low_pool, why) = if unix_calls.wow64_funcs.is_some() {
        match LowPool::init() {
            Ok(pool) => (Some(Arc::new(pool)), None),
            Err(e) => (None, Some(e)),
        }
    } else {
        (None, Some("no WoW64 table in lsteamclient.so".to_owned()))
    };
    match &why {
        Some(reason) => eprintln!("mn-steam-host: 32-bit calls: unavailable ({reason})"),
        None => eprintln!("mn-steam-host: 32-bit calls: ready"),
    }

    // SAFETY: Ignore `SIGPIPE` so client disconnects return `EPIPE` rather than terminating the host.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }

    if let Some(parent_str) = parent_arg {
        let parent_pid: libc::pid_t = parent_str.parse().unwrap_or(0);
        std::thread::spawn(move || {
            loop {
                // SAFETY: Signal 0 probes whether `parent_pid` is still alive.
                let alive = unsafe { libc::kill(parent_pid, 0) } == 0;
                let eperm = std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
                if !alive && !eperm {
                    // SAFETY: Parent VM process exited; terminate immediately as in `host.c`.
                    unsafe { libc::_exit(0) };
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        });
    }

    let Ok(sock_c) = CString::new(sock) else {
        eprintln!("mn-steam-host: invalid socket path");
        std::process::exit(2);
    };
    // SAFETY: Zeroed `sockaddr_un` with `sun_family = AF_UNIX`.
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    let sock_bytes = sock_c.as_bytes_with_nul();
    if sock_bytes.len() > addr.sun_path.len() {
        eprintln!("mn-steam-host: socket path too long");
        std::process::exit(2);
    }
    for (dst, &src) in addr.sun_path.iter_mut().zip(sock_bytes.iter()) {
        *dst = src as c_char;
    }

    // SAFETY: Create, bind, and listen on the Unix domain socket after unlinking any stale file.
    let listen_fd = unsafe {
        libc::unlink(sock_c.as_ptr());
        let s = libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0);
        let addr_len = size_of::<libc::sockaddr_un>() as libc::socklen_t;
        if s < 0
            || libc::bind(s, (&raw const addr).cast::<libc::sockaddr>(), addr_len) != 0
            || libc::listen(s, 64) != 0
        {
            let err = std::io::Error::last_os_error();
            eprintln!("mn-steam-host: {sock}: {err}");
            std::process::exit(2);
        }
        s
    };

    // SAFETY: `mn_calls`, `mn_calls_wow64`, and `mn_ncalls` are static symbols from `descriptors.o`.
    let (calls, calls_wow64) = unsafe {
        let n = mn_ncalls as usize;
        (
            std::slice::from_raw_parts(&raw const mn_calls, n),
            std::slice::from_raw_parts(&raw const mn_calls_wow64, n),
        )
    };
    let init_index = calls.iter().enumerate().find_map(|(idx, d)| {
        if d.name.is_null() {
            return None;
        }
        // SAFETY: `d.name` is a static NUL-terminated string in `descriptors.c`.
        let name = unsafe { CStr::from_ptr(d.name) };
        (name.to_bytes() == b"steamclient_init").then_some(idx as u32)
    });
    let tmppath = SendPtr(Box::leak(Box::new([0u8; TEMP_PATH_BUFFER_LENGTH])).as_mut_ptr());

    eprintln!("mn-steam-host: serving app {appid} on {sock}");
    loop {
        // SAFETY: `listen_fd` is a valid listening Unix socket descriptor.
        let client_raw = unsafe { libc::accept(listen_fd, ptr::null_mut(), ptr::null_mut()) };
        if client_raw < 0 {
            if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            break;
        }
        // SAFETY: `client_raw` is a newly accepted socket descriptor owned by the worker thread.
        let client_fd = unsafe { OwnedFd::from_raw_fd(client_raw) };
        let pool = low_pool.clone();
        let has_wow64 = unix_calls.wow64_funcs.is_some();
        std::thread::spawn(move || {
            serve_connection(
                client_fd,
                calls,
                calls_wow64,
                pool.as_deref(),
                has_wow64,
                init_index,
                tmppath.as_ptr(),
                |wow64, index, params| {
                    let table_ptr = unix_calls.table(wow64);
                    // SAFETY: `index < mn_ncalls` was validated by `unpack_request`, and `table_ptr` holds `mn_ncalls` entry points.
                    let func = unsafe { *table_ptr.add(index as usize) };
                    // SAFETY: `params` is a valid unpacked parameter struct for `index`.
                    unsafe { func(params.cast()) }
                },
                reg_log_setter,
            );
        });
    }
    // SAFETY: `listen_fd` was opened above and is no longer used after the accept loop ends.
    let _: c_int = unsafe { libc::close(listen_fd) };
}
