//! Keeps this computer and its display awake while a viewer is connected,
//! so the session does not end in sleep, or show a dark screen, while the
//! person at the viewer is only watching. One module per OS.
//!
//! On macOS it also turns the display on if it was off: while it sleeps,
//! the system lists no screen and cannot capture one.

/// Holds the computer awake until dropped.
pub struct KeepAwake(#[allow(dead_code)] imp::Hold);

impl KeepAwake {
    /// Starts holding the computer awake, and on macOS turns the display on.
    /// If the system refuses, the session goes on and the reason is printed.
    pub fn start(reason: &str) -> Self {
        let hold = imp::Hold::start(reason).unwrap_or_else(|err| {
            eprintln!("could not keep the computer awake: {err:#}");
            imp::Hold::none()
        });
        Self(hold)
    }
}

#[cfg(windows)]
mod imp {
    use std::sync::mpsc;

    use windows::Win32::System::Power::{
        ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
    };

    /// Windows ties the request to the thread that makes it, so a thread of
    /// its own makes it and waits; dropping the sender ends both.
    pub struct Hold {
        _stop: Option<mpsc::Sender<()>>,
    }

    impl Hold {
        pub fn start(_reason: &str) -> anyhow::Result<Self> {
            let (stop, stopped) = mpsc::channel::<()>();
            let (ready, started) = mpsc::channel();
            std::thread::Builder::new()
                .name("keep awake".into())
                .spawn(move || {
                    // SAFETY: takes flags only; it returns 0 on failure.
                    let previous = unsafe {
                        SetThreadExecutionState(
                            ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED,
                        )
                    };
                    let _ = ready.send(previous.0 != 0);
                    // Returns once the sender is dropped.
                    let _ = stopped.recv();
                    // SAFETY: as above. Clears this thread's request.
                    unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
                })?;
            anyhow::ensure!(
                started.recv().unwrap_or(false),
                "Windows did not take the request"
            );
            Ok(Self { _stop: Some(stop) })
        }

        pub fn none() -> Self {
            Self { _stop: None }
        }
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::c_void;

    use objc2_core_foundation::CFString;

    /// `kIOPMAssertionLevelOn`.
    const LEVEL_ON: u32 = 255;

    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        fn IOPMAssertionCreateWithName(
            assertion_type: *const c_void,
            level: u32,
            name: *const c_void,
            id: *mut u32,
        ) -> i32;
        fn IOPMAssertionRelease(id: u32) -> i32;
        fn IOPMAssertionDeclareUserActivity(
            name: *const c_void,
            user_type: u32,
            id: *mut u32,
        ) -> i32;
    }

    /// `kIOPMUserActiveLocal`: as if someone at the computer used it.
    const USER_ACTIVE_LOCAL: u32 = 0;

    /// A power assertion that keeps the display, and so the computer,
    /// awake. `pmset -g assertions` lists it while it is held.
    pub struct Hold(Option<u32>);

    impl Hold {
        pub fn start(reason: &str) -> anyhow::Result<Self> {
            let name = CFString::from_str(reason);
            wake_display(&name);
            let kind = CFString::from_str("PreventUserIdleDisplaySleep");
            let mut id = 0;
            // SAFETY: both strings live until the call returns, and `id`
            // is written only on success.
            let result = unsafe {
                IOPMAssertionCreateWithName(
                    (&*kind as *const CFString).cast(),
                    LEVEL_ON,
                    (&*name as *const CFString).cast(),
                    &mut id,
                )
            };
            anyhow::ensure!(result == 0, "IOKit refused the request ({result:#x})");
            Ok(Self(Some(id)))
        }

        pub fn none() -> Self {
            Self(None)
        }
    }

    /// Turns the display on if it is off, as a key press would. Waking it
    /// may show the lock screen. A failure is only printed: the session
    /// then finds no screen and says so.
    fn wake_display(name: &CFString) {
        let mut id = 0;
        // SAFETY: the string lives until the call returns, and `id` is
        // written only on success.
        let result = unsafe {
            IOPMAssertionDeclareUserActivity(
                (name as *const CFString).cast(),
                USER_ACTIVE_LOCAL,
                &mut id,
            )
        };
        if result == 0 {
            // The display stays on as long as the system keeps it on after
            // a key press; the other assertion keeps it on from then on.
            // SAFETY: `id` came from the call above and is released once.
            unsafe { IOPMAssertionRelease(id) };
        } else {
            eprintln!("could not turn the display on: IOKit refused ({result:#x})");
        }
    }

    impl Drop for Hold {
        fn drop(&mut self) {
            if let Some(id) = self.0 {
                // SAFETY: `id` came from IOPMAssertionCreateWithName and is
                // released once.
                unsafe { IOPMAssertionRelease(id) };
            }
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod imp {
    pub struct Hold;

    impl Hold {
        pub fn start(_reason: &str) -> anyhow::Result<Self> {
            Ok(Self)
        }

        pub fn none() -> Self {
            Self
        }
    }
}
