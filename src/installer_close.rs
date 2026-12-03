//! Answer Windows Installer's request to close before it replaces files.
//!
//! The installer's Restart Manager asks each process that holds a file with
//! WM_QUERYENDSESSION and WM_ENDSESSION (ENDSESSION_CLOSEAPP) sent to its
//! top-level windows. A process without a window cannot answer, and the
//! installer then reports that it could not close the apps (1611). This
//! module gives a process a hidden window that answers: it agrees to close
//! only when nothing would be interrupted, and it never stops running work.
//! Sign-out and shutdown keep their default handling.

/// What the process does when the installer asks it to close.
pub struct Handlers {
    /// True when closing now interrupts nothing. Answered within a few
    /// seconds; a process that cannot tell must answer false.
    pub can_close: Box<dyn Fn() -> bool + Send + Sync>,
    /// Close after the installer confirmed. Returns when the process has
    /// finished its exit or gave up waiting.
    pub close: Box<dyn Fn() + Send + Sync>,
}

/// Start answering for this process. Call once; later calls are ignored.
#[cfg(windows)]
pub fn listen(class: &'static str, handlers: Handlers) -> Result<(), String> {
    window::start(class, handlers)
}

#[cfg(not(windows))]
pub fn listen(_class: &'static str, _handlers: Handlers) -> Result<(), String> {
    Ok(())
}

#[cfg(windows)]
mod window {
    use super::Handlers;
    use std::sync::OnceLock;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, ENDSESSION_CLOSEAPP, GetMessageW, MSG,
        RegisterClassW, TranslateMessage, WM_ENDSESSION, WM_QUERYENDSESSION, WNDCLASSW,
    };

    static HANDLERS: OnceLock<Handlers> = OnceLock::new();

    unsafe extern "system" fn procedure(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let installer = (lparam as u32) & ENDSESSION_CLOSEAPP != 0;
        match (message, HANDLERS.get()) {
            (WM_QUERYENDSESSION, Some(handlers)) if installer => (handlers.can_close)() as LRESULT,
            (WM_ENDSESSION, Some(handlers)) if installer && wparam != 0 => {
                (handlers.close)();
                0
            }
            _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
        }
    }

    /// A hidden top-level window on its own thread. Message-only windows do
    /// not receive these messages, so the window has no parent.
    pub(super) fn start(class: &'static str, handlers: Handlers) -> Result<(), String> {
        if HANDLERS.set(handlers).is_err() {
            return Ok(());
        }
        let (ready, created) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("installer-close".into())
            .spawn(move || {
                let name: Vec<u16> = class.encode_utf16().chain(Some(0)).collect();
                let registration = WNDCLASSW {
                    lpfnWndProc: Some(procedure),
                    lpszClassName: name.as_ptr(),
                    ..Default::default()
                };
                let window = unsafe {
                    if RegisterClassW(&registration) == 0 {
                        std::ptr::null_mut()
                    } else {
                        CreateWindowExW(
                            0,
                            name.as_ptr(),
                            name.as_ptr(),
                            0,
                            0,
                            0,
                            0,
                            0,
                            std::ptr::null_mut(),
                            std::ptr::null_mut(),
                            std::ptr::null_mut(),
                            std::ptr::null(),
                        )
                    }
                };
                let _ = ready.send(!window.is_null());
                if window.is_null() {
                    return;
                }
                let mut message: MSG = unsafe { std::mem::zeroed() };
                while unsafe { GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) } > 0 {
                    unsafe {
                        TranslateMessage(&message);
                        DispatchMessageW(&message);
                    }
                }
            })
            .map_err(|_| "Cannot start the thread for the installer's close request.")?;
        match created.recv() {
            Ok(true) => Ok(()),
            _ => Err("Cannot create the window for the installer's close request.".into()),
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::{Handlers, listen};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        ENDSESSION_CLOSEAPP, FindWindowW, SendMessageW, WM_ENDSESSION, WM_QUERYENDSESSION,
    };

    // The handlers are process-wide, so one test covers every message.
    #[test]
    fn only_the_installer_request_reaches_the_handlers() {
        let class = "moyAI.InstallerClose.Test";
        let allowed = Arc::new(AtomicBool::new(false));
        let closed = Arc::new(AtomicUsize::new(0));
        let (can, done) = (allowed.clone(), closed.clone());
        listen(
            class,
            Handlers {
                can_close: Box::new(move || can.load(Ordering::SeqCst)),
                close: Box::new(move || {
                    done.fetch_add(1, Ordering::SeqCst);
                }),
            },
        )
        .expect("listen");
        let name: Vec<u16> = class.encode_utf16().chain(Some(0)).collect();
        let window = unsafe { FindWindowW(name.as_ptr(), name.as_ptr()) };
        assert!(
            !window.is_null(),
            "the hidden window must be a top-level window"
        );
        let send =
            |message, wparam, lparam| unsafe { SendMessageW(window, message, wparam, lparam) };
        let installer = ENDSESSION_CLOSEAPP as isize;

        // Busy: refuse the installer.
        assert_eq!(send(WM_QUERYENDSESSION, 0, installer), 0);
        // Idle: agree.
        allowed.store(true, Ordering::SeqCst);
        assert_eq!(send(WM_QUERYENDSESSION, 0, installer), 1);
        // The installer cancelled: do not close.
        send(WM_ENDSESSION, 0, installer);
        assert_eq!(closed.load(Ordering::SeqCst), 0);
        // The installer confirmed: close once.
        send(WM_ENDSESSION, 1, installer);
        assert_eq!(closed.load(Ordering::SeqCst), 1);
        // Sign-out or shutdown keeps the default handling and never closes here.
        allowed.store(false, Ordering::SeqCst);
        assert_eq!(send(WM_QUERYENDSESSION, 0, 0), 1);
        send(WM_ENDSESSION, 1, 0);
        assert_eq!(closed.load(Ordering::SeqCst), 1);
        // A second listen keeps the first handlers.
        listen(
            "moyAI.InstallerClose.Second",
            Handlers {
                can_close: Box::new(|| true),
                close: Box::new(|| {}),
            },
        )
        .expect("second listen is ignored");
        assert_eq!(send(WM_QUERYENDSESSION, 0, installer), 0);
    }
}
