//! Process-wide signal handling for bounded graceful cleanup.
//!
//! SIGINT, SIGTERM and SIGHUP all set a single stop flag. The host and capture
//! loops poll that flag at least every 100 ms; the active encoder child is
//! killed on teardown so blocked reads/writes unblock without waiting for a
//! frame. The handler only uses async-signal-safe atomics and `write(2)`.

use anyhow::{Context, Result};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

static STOP: AtomicBool = AtomicBool::new(false);
static RECEIVED: AtomicI32 = AtomicI32::new(0);

pub fn stop_flag() -> &'static AtomicBool {
    &STOP
}

pub fn received_signal() -> Option<i32> {
    let signal = RECEIVED.load(Ordering::SeqCst);
    if signal == 0 {
        None
    } else {
        Some(signal)
    }
}

pub fn signal_name(signal: i32) -> &'static str {
    match signal {
        libc::SIGINT => "SIGINT",
        libc::SIGTERM => "SIGTERM",
        libc::SIGHUP => "SIGHUP",
        _ => "signal",
    }
}

extern "C" fn handle_signal(signal: libc::c_int) {
    let first = RECEIVED.swap(signal, Ordering::SeqCst) == 0;
    STOP.store(true, Ordering::SeqCst);
    if first {
        let message: &[u8] = match signal {
            libc::SIGINT => b"\nsignal: SIGINT received\n",
            libc::SIGTERM => b"\nsignal: SIGTERM received\n",
            libc::SIGHUP => b"\nsignal: SIGHUP received\n",
            _ => b"\nsignal: received\n",
        };
        unsafe {
            libc::write(
                libc::STDERR_FILENO,
                message.as_ptr() as *const libc::c_void,
                message.len(),
            );
        }
    }
}

pub fn install() -> Result<()> {
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = handle_signal as *const () as libc::sighandler_t;
        libc::sigemptyset(&mut action.sa_mask);
        action.sa_flags = 0;
        for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            if libc::sigaction(signal, &action, std::ptr::null_mut()) != 0 {
                return Err(std::io::Error::last_os_error())
                    .with_context(|| format!("failed to install {} handler", signal_name(signal)));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signal_names_are_stable() {
        assert_eq!(signal_name(libc::SIGINT), "SIGINT");
        assert_eq!(signal_name(libc::SIGTERM), "SIGTERM");
        assert_eq!(signal_name(libc::SIGHUP), "SIGHUP");
    }
}
