use core::ffi::{c_int, CStr};

pub const MN_CLOCK_PORT: &CStr = c"/dev/virtio-ports/mn.clock";
pub const NS_PER_SEC: u64 = 1_000_000_000;
pub const MAX_JUMP_NS: u64 = 315_360_000 * NS_PER_SEC;

const PREFIX: &[u8] = b"time ";
const MAX_LINE_LEN: usize = 255;

pub fn parse_time_line(line: &[u8]) -> Option<u64> {
    let rest = line.strip_prefix(PREFIX)?;
    if rest.is_empty() {
        return None;
    }
    let mut val: u64 = 0;
    for &b in rest {
        if !b.is_ascii_digit() {
            return None;
        }
        val = val.checked_mul(10)?.checked_add(u64::from(b - b'0'))?;
    }
    if val == 0 {
        return None;
    }
    Some(val)
}

pub fn compute_clock_delta(host_ns: u64, guest_sec: i64, guest_nsec: i64) -> Option<(i64, i64)> {
    if guest_sec < 0 || guest_nsec < 0 {
        return None;
    }
    let sec_u = u64::try_from(guest_sec).ok()?;
    let nsec_u = u64::try_from(guest_nsec).ok()?;
    let guest_ns = sec_u.checked_mul(NS_PER_SEC)?.checked_add(nsec_u)?;
    if host_ns <= guest_ns {
        return None;
    }
    let diff_ns = host_ns - guest_ns;
    if diff_ns <= NS_PER_SEC || diff_ns > MAX_JUMP_NS {
        return None;
    }
    let sec = diff_ns / NS_PER_SEC;
    let delta_sec = i64::try_from(sec).ok()?;
    if delta_sec < 0 {
        return None;
    }
    let delta_nsec = (diff_ns % NS_PER_SEC) as i64;
    Some((delta_sec, delta_nsec))
}

struct LineFramer {
    buf: [u8; 256],
    len: usize,
    discard: bool,
}

impl LineFramer {
    const fn new() -> Self {
        Self {
            buf: [0; 256],
            len: 0,
            discard: false,
        }
    }

    fn feed(&mut self, chunk: &[u8], mut on_line: impl FnMut(&[u8])) {
        for &c in chunk {
            if c == b'\n' {
                if !self.discard {
                    let mut end = self.len;
                    if end > 0 && self.buf[end - 1] == b'\r' {
                        end -= 1;
                    }
                    on_line(&self.buf[..end]);
                }
                self.len = 0;
                self.discard = false;
            } else if !self.discard {
                if c == 0 || self.len >= MAX_LINE_LEN {
                    self.discard = true;
                } else {
                    self.buf[self.len] = c;
                    self.len += 1;
                }
            }
        }
    }
}

fn last_errno() -> c_int {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

fn strerror_owned(err: c_int) -> String {
    // SAFETY: `strerror` returns a static or thread-local NUL-terminated string for `err`.
    let ptr = unsafe { libc::strerror(err) };
    if ptr.is_null() {
        return format!("error {err}");
    }
    // SAFETY: `ptr` is non-null and NUL-terminated per POSIX `strerror`.
    unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned()
}

#[cfg(target_os = "linux")]
fn maybe_step_clock(host_ns: u64) {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    const _: () = assert!(core::mem::size_of::<libc::timex>() == 208);

    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `now` is a valid mutable `timespec`.
    if unsafe { libc::clock_gettime(libc::CLOCK_REALTIME, &raw mut now) } < 0 {
        eprintln!(
            "mn-clock-sync: clock_gettime failed: {}",
            strerror_owned(last_errno())
        );
        return;
    }

    #[allow(clippy::useless_conversion)]
    let Some((delta_sec, delta_nsec)) =
        compute_clock_delta(host_ns, i64::from(now.tv_sec), i64::from(now.tv_nsec))
    else {
        return;
    };

    // SAFETY: `libc::timex` is a plain C struct; all-zero initialization matches C `memset(&tx, 0, sizeof(tx))`.
    let mut tx: libc::timex = unsafe { core::mem::zeroed() };
    tx.modes = 0x0100 | 0x2000; // ADJ_SETOFFSET | ADJ_NANO
    tx.time.tv_sec = delta_sec as libc::time_t;
    tx.time.tv_usec = delta_nsec as libc::suseconds_t;

    // SAFETY: `tx` is initialized with `ADJ_SETOFFSET | ADJ_NANO` and valid offset fields.
    if unsafe { libc::clock_adjtime(libc::CLOCK_REALTIME, &raw mut tx) } < 0 {
        eprintln!(
            "mn-clock-sync: clock_adjtime failed: {}",
            strerror_owned(last_errno())
        );
    } else {
        eprintln!(
            "mn-clock-sync: stepped CLOCK_REALTIME forward by {}.{:03}s",
            delta_sec,
            delta_nsec / 1_000_000
        );
    }
}

#[cfg(not(target_os = "linux"))]
fn maybe_step_clock(_host_ns: u64) {}

pub fn mn_clock_sync_main() -> c_int {
    // SAFETY: `MN_CLOCK_PORT` is a valid static NUL-terminated path.
    let fd = unsafe { libc::open(MN_CLOCK_PORT.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
    if fd < 0 {
        let err = last_errno();
        if err == libc::ENOENT {
            return 0;
        }
        eprintln!(
            "mn-clock-sync: open {} failed: {}",
            MN_CLOCK_PORT.to_string_lossy(),
            strerror_owned(err)
        );
        return 1;
    }

    let mut framer = LineFramer::new();
    let mut chunk = [0u8; 256];

    loop {
        // SAFETY: `fd` is open and `chunk` is a valid 256-byte buffer.
        let n = unsafe { libc::read(fd, chunk.as_mut_ptr().cast(), chunk.len()) };
        if n < 0 {
            let err = last_errno();
            if err == libc::EINTR {
                continue;
            }
            eprintln!("mn-clock-sync: read failed: {}", strerror_owned(err));
            // SAFETY: `fd` is an open file descriptor owned by this function.
            unsafe { libc::close(fd) };
            return 1;
        }
        if n == 0 {
            break;
        }
        framer.feed(&chunk[..n as usize], |line| {
            if let Some(host_ns) = parse_time_line(line) {
                maybe_step_clock(host_ns);
            }
        });
    }

    // SAFETY: `fd` is an open file descriptor owned by this function.
    unsafe { libc::close(fd) };
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_time_line_valid_and_invalid() {
        assert_eq!(parse_time_line(b"time 1"), Some(1));
        assert_eq!(
            parse_time_line(b"time 1733516401123456789"),
            Some(1_733_516_401_123_456_789)
        );
        assert_eq!(
            parse_time_line(b"time 18446744073709551615"),
            Some(u64::MAX)
        );

        // Reject 0, overflow, whitespace, signs, junk, missing prefix
        assert_eq!(parse_time_line(b"time 0"), None);
        assert_eq!(parse_time_line(b"time 0000"), None);
        assert_eq!(parse_time_line(b"time 18446744073709551616"), None);
        assert_eq!(parse_time_line(b"time "), None);
        assert_eq!(parse_time_line(b"time  123"), None);
        assert_eq!(parse_time_line(b"time 123 "), None);
        assert_eq!(parse_time_line(b"time +123"), None);
        assert_eq!(parse_time_line(b"time -123"), None);
        assert_eq!(parse_time_line(b"time 123abc"), None);
        assert_eq!(parse_time_line(b"123"), None);
        assert_eq!(parse_time_line(b"times 123"), None);
        assert_eq!(parse_time_line(b""), None);
    }

    #[test]
    fn compute_clock_delta_bounds() {
        // Negative sec or nsec rejected
        assert_eq!(compute_clock_delta(5 * NS_PER_SEC, -1, 0), None);
        assert_eq!(compute_clock_delta(5 * NS_PER_SEC, 0, -1), None);

        // Guest ns overflow rejected
        assert_eq!(compute_clock_delta(u64::MAX, i64::MAX, 0), None);

        // host <= guest rejected
        assert_eq!(compute_clock_delta(10 * NS_PER_SEC, 10, 0), None);
        assert_eq!(compute_clock_delta(9 * NS_PER_SEC, 10, 0), None);

        // diff <= 1s rejected, diff == 1s + 1ns accepted
        assert_eq!(compute_clock_delta(11 * NS_PER_SEC, 10, 0), None);
        assert_eq!(
            compute_clock_delta(11 * NS_PER_SEC + 1, 10, 0),
            Some((1, 1))
        );

        // Exact MAX_JUMP_NS accepted, MAX_JUMP_NS + 1 rejected
        assert_eq!(
            compute_clock_delta(MAX_JUMP_NS + 100, 0, 100),
            Some((315_360_000, 0))
        );
        assert_eq!(compute_clock_delta(MAX_JUMP_NS + 101, 0, 100), None);

        // Normal forward step
        assert_eq!(
            compute_clock_delta(12 * NS_PER_SEC + 500_000_000, 10, 250_000_000),
            Some((2, 250_000_000))
        );
    }

    #[test]
    fn line_framing_handles_crlf_nul_overflow_and_chunks() {
        let mut framer = LineFramer::new();
        let mut seen = Vec::new();

        framer.feed(b"time 100\r\nti", |l| seen.push(l.to_vec()));
        framer.feed(b"me 200\n", |l| seen.push(l.to_vec()));
        assert_eq!(seen, vec![b"time 100".to_vec(), b"time 200".to_vec()]);
        seen.clear();

        // Embedded NUL discards the line
        framer.feed(b"time \0 300\ntime 400\n", |l| seen.push(l.to_vec()));
        assert_eq!(seen, vec![b"time 400".to_vec()]);
        seen.clear();

        // Overflow (> 255 bytes before '\n') discards the line, recovers on next '\n'
        let mut long_line = vec![b'a'; 256];
        long_line.push(b'\n');
        long_line.extend_from_slice(b"time 500\n");
        framer.feed(&long_line, |l| seen.push(l.to_vec()));
        assert_eq!(seen, vec![b"time 500".to_vec()]);
        seen.clear();

        // Exact 255-byte line is accepted
        let mut exact_255 = b"time ".to_vec();
        exact_255.resize(255, b'1');
        exact_255.push(b'\n');
        framer.feed(&exact_255, |l| seen.push(l.to_vec()));
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].len(), 255);
    }
}
