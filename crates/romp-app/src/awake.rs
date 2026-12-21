//! Keeps the system from idling to sleep or activating the screen saver / screen lock
//! while a game or Netplay guest session is open (gamepad input does not reset OS idle timers).

#[cfg(target_os = "macos")]
pub struct Awake(
    objc2::rc::Retained<objc2::runtime::ProtocolObject<dyn objc2::runtime::NSObjectProtocol>>,
);

#[cfg(target_os = "macos")]
impl Awake {
    pub fn begin() -> Self {
        use objc2_foundation::{ns_string, NSActivityOptions, NSProcessInfo};
        let activity = NSProcessInfo::processInfo().beginActivityWithOptions_reason(
            NSActivityOptions::UserInitiated | NSActivityOptions::LatencyCritical,
            ns_string!("Playing a game"),
        );
        Self(activity)
    }
}

#[cfg(target_os = "macos")]
impl Drop for Awake {
    fn drop(&mut self) {
        unsafe { objc2_foundation::NSProcessInfo::processInfo().endActivity(&self.0) };
    }
}

#[cfg(target_os = "windows")]
pub struct Awake;

#[cfg(target_os = "windows")]
impl Awake {
    pub fn begin() -> Self {
        use windows_sys::Win32::System::Power::{
            SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED,
        };
        unsafe {
            SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED);
        }
        Self
    }
}

#[cfg(target_os = "windows")]
impl Drop for Awake {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Power::{SetThreadExecutionState, ES_CONTINUOUS};
        unsafe {
            SetThreadExecutionState(ES_CONTINUOUS);
        }
    }
}

#[cfg(target_os = "linux")]
pub struct Awake {
    child: Option<std::process::Child>,
    _stdin: Option<std::process::ChildStdin>,
}

#[cfg(target_os = "linux")]
impl Awake {
    pub fn begin() -> Self {
        use std::process::{Command, Stdio};

        let desktop = std::env::var("XDG_CURRENT_DESKTOP")
            .unwrap_or_default()
            .to_ascii_uppercase();

        let mut candidates: Vec<(&str, Vec<&str>)> = Vec::new();
        if desktop.contains("KDE") {
            candidates.push(("kde-inhibit", vec!["--power", "--screenSaver", "cat"]));
        } else if desktop.contains("GNOME") {
            candidates.push((
                "gnome-session-inhibit",
                vec![
                    "--inhibit",
                    "idle:suspend",
                    "--reason",
                    "Playing a game",
                    "cat",
                ],
            ));
        }
        candidates.push(("kde-inhibit", vec!["--power", "--screenSaver", "cat"]));
        candidates.push((
            "gnome-session-inhibit",
            vec![
                "--inhibit",
                "idle:suspend",
                "--reason",
                "Playing a game",
                "cat",
            ],
        ));
        candidates.push((
            "systemd-inhibit",
            vec![
                "--what=idle:sleep",
                "--who=RomP Netplay",
                "--why=Playing a game",
                "--mode=block",
                "cat",
            ],
        ));

        for (prog, args) in candidates {
            if let Ok(mut child) = Command::new(prog)
                .args(&args)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                let stdin = child.stdin.take();
                return Self {
                    child: Some(child),
                    _stdin: stdin,
                };
            }
        }

        Self {
            child: None,
            _stdin: None,
        }
    }
}

#[cfg(target_os = "linux")]
impl Drop for Awake {
    fn drop(&mut self) {
        self._stdin.take();
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
pub struct Awake;

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
impl Awake {
    pub fn begin() -> Self {
        Self
    }
}
