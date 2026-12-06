// Clean-room MIT per-slot TX queue with 256 KiB cap, latest[256] hid-input coalescing, and control barriers.

use std::ffi::c_int;

pub const TX_CAP: usize = 256 * 1024;

pub struct PadTxQueue {
    pending: Vec<u8>,
    pending_off: usize,
    latest: [Option<Vec<u8>>; 256],
    fifo: [u8; 256],
    fifo_len: usize,
}

impl Default for PadTxQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl PadTxQueue {
    pub fn new() -> Self {
        Self {
            pending: Vec::new(),
            pending_off: 0,
            latest: std::array::from_fn(|_| None),
            fifo: [0; 256],
            fifo_len: 0,
        }
    }

    pub fn clear(&mut self) {
        self.pending.clear();
        self.pending_off = 0;
        for i in 0..self.fifo_len {
            let id = self.fifo[i] as usize;
            self.latest[id] = None;
        }
        self.fifo_len = 0;
    }

    pub fn bytes(&self) -> usize {
        let mut total = self.pending.len().saturating_sub(self.pending_off);
        for i in 0..self.fifo_len {
            let id = self.fifo[i] as usize;
            if let Some(ref line) = self.latest[id] {
                total += line.len();
            }
        }
        total
    }

    fn append_pending(&mut self, data: &[u8]) -> Result<(), i32> {
        if data.is_empty() {
            return Ok(());
        }
        let avail = self.pending.len().saturating_sub(self.pending_off);
        if avail + data.len() > TX_CAP {
            return Err(libc::ENOSPC);
        }
        if self.pending_off > 0 && self.pending.len() + data.len() > self.pending.capacity() {
            if avail > 0 {
                self.pending.copy_within(self.pending_off.., 0);
            }
            self.pending.truncate(avail);
            self.pending_off = 0;
        }
        if self.pending.len() + data.len() > self.pending.capacity() {
            let mut new_cap = if self.pending.capacity() == 0 {
                4096
            } else {
                self.pending.capacity()
            };
            while new_cap < self.pending.len() + data.len() {
                new_cap *= 2;
            }
            if new_cap > TX_CAP {
                new_cap = TX_CAP;
            }
            self.pending.reserve_exact(new_cap - self.pending.len());
        }
        self.pending.extend_from_slice(data);
        Ok(())
    }

    fn evict_oldest_latest(&mut self) {
        if self.fifo_len == 0 {
            return;
        }
        let id = self.fifo[0] as usize;
        self.latest[id] = None;
        if self.fifo_len > 1 {
            self.fifo.copy_within(1..self.fifo_len, 0);
        }
        self.fifo_len -= 1;
    }

    pub fn promote_all(&mut self) {
        if self.fifo_len == 0 {
            return;
        }
        for i in 0..self.fifo_len {
            let id = self.fifo[i] as usize;
            if let Some(line) = self.latest[id].take() {
                let _ = self.append_pending(&line);
            }
        }
        self.fifo_len = 0;
    }

    pub fn push_control(&mut self, line: &[u8]) -> Result<(), i32> {
        if line.is_empty() || line.len() > TX_CAP {
            return Err(libc::EINVAL);
        }
        while self.fifo_len > 0 && self.bytes() + line.len() > TX_CAP {
            self.evict_oldest_latest();
        }
        if self.bytes() + line.len() > TX_CAP {
            return Err(libc::ENOSPC);
        }
        self.promote_all();
        self.append_pending(line)
    }

    pub fn push_hid_input(&mut self, report_id: u8, line: &[u8]) -> Result<(), i32> {
        if line.is_empty() || line.len() > TX_CAP {
            return Err(libc::EINVAL);
        }
        if self.pending.len() == self.pending_off && self.fifo_len == 0 {
            return self.append_pending(line);
        }
        let cur_total = self.bytes();
        let idx = report_id as usize;
        if let Some(ref existing) = self.latest[idx] {
            if cur_total - existing.len() + line.len() > TX_CAP {
                return Err(libc::ENOSPC);
            }
            self.latest[idx] = Some(line.to_vec());
            return Ok(());
        }
        if cur_total + line.len() > TX_CAP {
            return Err(libc::ENOSPC);
        }
        self.latest[idx] = Some(line.to_vec());
        self.fifo[self.fifo_len] = report_id;
        self.fifo_len += 1;
        Ok(())
    }

    pub fn has_pending(&self) -> bool {
        self.pending.len() > self.pending_off || self.fifo_len > 0
    }

    /// Flushes as many bytes as possible to `fd` without blocking.
    /// Returns `Ok((written, eagain))` on write progress or `EAGAIN`/`EWOULDBLOCK`,
    /// or `Err(errno)` on hard errors (`EPIPE` on EOF or other `errno`).
    pub fn flush_fd(&mut self, fd: c_int) -> Result<(usize, bool), i32> {
        if fd < 0 {
            return Err(libc::EINVAL);
        }
        let mut total_written = 0usize;
        loop {
            if self.pending_off == self.pending.len() {
                self.pending.clear();
                self.pending_off = 0;
                if self.fifo_len == 0 {
                    return Ok((total_written, false));
                }
                self.promote_all();
            }
            let rem = &self.pending[self.pending_off..];
            // SAFETY: `rem` is a valid non-empty byte slice; `fd` is checked >= 0.
            let n = unsafe { libc::write(fd, rem.as_ptr().cast(), rem.len()) };
            if n > 0 {
                self.pending_off += n as usize;
                total_written += n as usize;
                continue;
            }
            if n == 0 {
                return Err(libc::EPIPE);
            }
            // SAFETY: `__error()` returns the thread-local errno pointer on macOS.
            let err = unsafe { *libc::__error() };
            if err == libc::EINTR {
                continue;
            }
            if err == libc::EAGAIN || err == libc::EWOULDBLOCK {
                return Ok((total_written, true));
            }
            return Err(err);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn last_errno() -> i32 {
        // SAFETY: `__error()` returns the thread-local errno pointer on macOS.
        unsafe { *libc::__error() }
    }

    #[test]
    fn test_txq_coalescing_and_cap() {
        let mut pfd = [-1 as c_int; 2];
        // SAFETY: `pfd` points to a 2-element array of c_int.
        assert_eq!(unsafe { libc::pipe(pfd.as_mut_ptr()) }, 0);
        // SAFETY: Setting O_NONBLOCK on freshly opened pipe descriptors.
        unsafe {
            assert_eq!(libc::fcntl(pfd[0], libc::F_SETFL, libc::O_NONBLOCK), 0);
            assert_eq!(libc::fcntl(pfd[1], libc::F_SETFL, libc::O_NONBLOCK), 0);
        }

        let mut q = PadTxQueue::new();

        // Saturate the pipe so txq holds non-empty pending data under backpressure.
        let mut fill = vec![b'X'; 4096];
        fill[4095] = b'\n';
        for _ in 0..64 {
            assert_eq!(q.push_control(&fill), Ok(()));
            let res = q.flush_fd(pfd[1]);
            assert!(res.is_ok());
            if q.has_pending() {
                break;
            }
        }
        assert!(q.has_pending());

        let a1 = b"hid-input 01aaaa\n";
        let b1 = b"hid-input 02bbbb\n";
        let a2 = b"hid-input 01cccc\n";
        let a3 = b"hid-input 01dddd\n";
        let c1 = b"hid-input 03eeee\n";
        assert_eq!(q.push_hid_input(1, a1), Ok(()));
        assert_eq!(q.push_hid_input(2, b1), Ok(()));
        assert_eq!(q.push_hid_input(1, a2), Ok(()));
        assert_eq!(q.push_hid_input(1, a3), Ok(()));
        assert_eq!(q.push_hid_input(3, c1), Ok(()));

        assert_eq!(q.fifo_len, 3);
        assert_eq!(&q.fifo[..3], &[1, 2, 3]);
        assert_eq!(q.latest[1].as_deref(), Some(a3.as_slice()));
        assert_eq!(q.latest[2].as_deref(), Some(b1.as_slice()));
        assert_eq!(q.latest[3].as_deref(), Some(c1.as_slice()));

        // Control message acts as ordering barrier: promotes latest in FIFO order before remove\n.
        assert_eq!(q.push_control(b"remove\n"), Ok(()));
        assert_eq!(q.fifo_len, 0);

        // Drain pipe and flush remaining txq; verify exact tail order.
        let mut drained = Vec::with_capacity(512 * 1024);
        let mut tmp = [0u8; 8192];
        loop {
            // SAFETY: `tmp` is a valid mutable byte buffer and `pfd[0]` is a valid fd.
            let r = unsafe { libc::read(pfd[0], tmp.as_mut_ptr().cast(), tmp.len()) };
            if r > 0 {
                drained.extend_from_slice(&tmp[..r as usize]);
            }
            let _ = q.flush_fd(pfd[1]);
            if !q.has_pending() && r < 0 && last_errno() == libc::EAGAIN {
                break;
            }
        }
        let expected_tail = b"hid-input 01dddd\nhid-input 02bbbb\nhid-input 03eeee\nremove\n";
        assert!(drained.len() >= expected_tail.len());
        assert!(drained.ends_with(expected_tail));

        // SAFETY: Closing pipe descriptors opened in this test.
        unsafe {
            libc::close(pfd[0]);
            libc::close(pfd[1]);
        }

        // 256 KiB cap enforcement & control-barrier eviction of stale hid-input latest entries.
        let mut q = PadTxQueue::new();
        let mut chunk = vec![b'A'; 1024];
        chunk[1023] = b'\n';
        for _ in 0..255 {
            assert_eq!(q.push_control(&chunk), Ok(()));
        }
        // pending = 255 KiB; push 1 KiB hid-input into latest[1] -> total = 256 KiB.
        let mut hid_chunk = vec![b'0'; 1024];
        hid_chunk[..10].copy_from_slice(b"hid-input ");
        hid_chunk[1023] = b'\n';
        assert_eq!(q.push_hid_input(1, &hid_chunk), Ok(()));
        assert_eq!(q.bytes(), TX_CAP);

        // Pushing a 1 KiB control message evicts latest[1] so the critical control barrier still fits.
        assert_eq!(q.push_control(&chunk), Ok(()));
        assert_eq!(q.bytes(), TX_CAP);
        assert_eq!(q.push_control(b"remove\n"), Err(libc::ENOSPC));
        assert_eq!(q.push_hid_input(1, b"hid-input 0100\n"), Err(libc::ENOSPC));
    }
}
