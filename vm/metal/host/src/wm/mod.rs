//! Host-side winemetal forwarder (`vm/metal/wm/host/*` & host halves of `cmdlist.c`,
//! `marshal.c`, `slots.c`).

pub mod cmdlist;
pub mod dispatch;
pub mod events;
pub mod htable;
pub mod invoke;
pub mod loader;
pub mod marshal;
pub mod memory;
pub mod present;
pub mod slots;
pub mod types;

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::MutexGuard;

    pub(crate) fn test_lock() -> MutexGuard<'static, ()> {
        crate::executor::tests::test_lock()
    }
}
