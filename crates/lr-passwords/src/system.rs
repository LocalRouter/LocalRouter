//! What locking has to know about the computer.

use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;

#[async_trait]
pub trait System: Send + Sync {
    /// The clock on the wall: it goes on while the computer sleeps.
    fn now_ms(&self) -> u64;
    /// `None` where it cannot be told.
    async fn screen_locked(&self) -> Option<bool>;
    /// For how long nobody used the computer.
    async fn idle_ms(&self) -> Option<u64>;
}

pub struct RealSystem;

#[async_trait]
impl System for RealSystem {
    fn now_ms(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64
    }

    #[cfg(target_os = "macos")]
    async fn screen_locked(&self) -> Option<bool> {
        let plist = output("/usr/sbin/ioreg", &["-n", "Root", "-d1", "-a"]).await?;
        mac_screen_locked(&plist)
    }
    #[cfg(target_os = "macos")]
    async fn idle_ms(&self) -> Option<u64> {
        let args = ["-c", "IOHIDSystem", "-d4", "-r", "-k", "HIDIdleTime"];
        mac_idle_ms(&output("/usr/sbin/ioreg", &args).await?)
    }

    #[cfg(target_os = "linux")]
    async fn screen_locked(&self) -> Option<bool> {
        loginctl(self.now_ms()).await?.0
    }
    #[cfg(target_os = "linux")]
    async fn idle_ms(&self) -> Option<u64> {
        loginctl(self.now_ms()).await?.1
    }

    #[cfg(windows)]
    async fn screen_locked(&self) -> Option<bool> {
        Some(windows::screen_locked())
    }
    #[cfg(windows)]
    async fn idle_ms(&self) -> Option<u64> {
        windows::idle_ms()
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    async fn screen_locked(&self) -> Option<bool> {
        None
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    async fn idle_ms(&self) -> Option<u64> {
        None
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
async fn output(program: &str, args: &[&str]) -> Option<String> {
    let run = tokio::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(std::time::Duration::from_secs(5), run)
        .await
        .ok()?
        .ok()?;
    let ok = output.status.success();
    ok.then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// From `ioreg -n Root -d1 -a`.
#[cfg(any(target_os = "macos", test))]
fn mac_screen_locked(plist: &str) -> Option<bool> {
    let mut found = None;
    for key in [
        "<key>IOConsoleLocked</key>",
        "<key>CGSSessionScreenIsLocked</key>",
    ] {
        for (at, _) in plist.match_indices(key) {
            let value = plist[at + key.len()..].trim_start();
            if value.starts_with("<true/>") {
                return Some(true);
            } else if value.starts_with("<false/>") {
                found = Some(false);
            }
        }
    }
    found
}

/// From `ioreg -c IOHIDSystem -d4 -r -k HIDIdleTime`, in nanoseconds.
#[cfg(any(target_os = "macos", test))]
fn mac_idle_ms(text: &str) -> Option<u64> {
    text.split("\"HIDIdleTime\"")
        .skip(1)
        .filter_map(|rest| {
            let digits: String = rest
                .trim_start_matches([' ', '='])
                .chars()
                .take_while(char::is_ascii_digit)
                .collect();
            digits.parse::<u64>().ok()
        })
        .min()
        .map(|ns| ns / 1_000_000)
}

#[cfg(target_os = "linux")]
async fn loginctl(now_ms: u64) -> Option<(Option<bool>, Option<u64>)> {
    let session = std::env::var("XDG_SESSION_ID").unwrap_or_else(|_| "auto".into());
    let args = [
        "show-session",
        &session,
        "-p",
        "LockedHint",
        "-p",
        "IdleHint",
        "-p",
        "IdleSinceHint",
    ];
    Some(parse_loginctl(&output("loginctl", &args).await?, now_ms))
}

#[cfg(any(target_os = "linux", test))]
fn parse_loginctl(text: &str, now_ms: u64) -> (Option<bool>, Option<u64>) {
    let value = |name: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix('='))
    };
    let locked = value("LockedHint").map(|value| value == "yes");
    // In microseconds.
    let since: u64 = value("IdleSinceHint")
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let idle = value("IdleHint").map(|value| match value {
        "yes" if since > 0 => now_ms.saturating_sub(since / 1000),
        _ => 0,
    });
    (locked, idle)
}

#[cfg(windows)]
mod windows {
    use windows_sys::Win32::System::StationsAndDesktops::{
        CloseDesktop, OpenInputDesktop, SwitchDesktop, DESKTOP_SWITCHDESKTOP,
    };
    use windows_sys::Win32::System::SystemInformation::GetTickCount;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};

    /// A program of the user cannot switch to the desktop that gets the
    /// input while that is the one of the lock screen.
    pub fn screen_locked() -> bool {
        // SAFETY: the handle is checked, and closed once.
        unsafe {
            let desktop = OpenInputDesktop(0, 0, DESKTOP_SWITCHDESKTOP);
            if desktop.is_null() {
                return true;
            }
            let switched = SwitchDesktop(desktop);
            CloseDesktop(desktop);
            switched == 0
        }
    }

    pub fn idle_ms() -> Option<u64> {
        let mut info = LASTINPUTINFO {
            cbSize: size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        // SAFETY: `info` is of the size it says.
        let (known, now) = unsafe { (GetLastInputInfo(&mut info), GetTickCount()) };
        (known != 0).then(|| u64::from(now.wrapping_sub(info.dwTime)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_screen_lock_and_idle_time() {
        let plist = |value: &str| {
            format!("<key>IOConsoleLocked</key>\n\t<{value}/>\n<key>Other</key><true/>")
        };
        assert_eq!(mac_screen_locked(&plist("true")), Some(true));
        assert_eq!(mac_screen_locked(&plist("false")), Some(false));
        assert_eq!(mac_screen_locked("<key>Other</key><true/>"), None);
        let session =
            "<key>IOConsoleLocked</key><false/><key>CGSSessionScreenIsLocked</key><true/>";
        assert_eq!(mac_screen_locked(session), Some(true));

        let idle = "  \"HIDIdleTime\" = 90000000000\n  \"HIDIdleTime\" = 5000000\n";
        assert_eq!(mac_idle_ms(idle), Some(5));
        assert_eq!(mac_idle_ms("nothing"), None);
    }

    #[test]
    fn linux_screen_lock_and_idle_time() {
        let text = "LockedHint=yes\nIdleHint=yes\nIdleSinceHint=5000000\n";
        assert_eq!(parse_loginctl(text, 65_000), (Some(true), Some(60_000)));
        let text = "LockedHint=no\nIdleHint=no\nIdleSinceHint=5000000\n";
        assert_eq!(parse_loginctl(text, 65_000), (Some(false), Some(0)));
        assert_eq!(parse_loginctl("", 0), (None, None));
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn this_mac_can_tell() {
        assert!(RealSystem.idle_ms().await.is_some());
        assert!(RealSystem.screen_locked().await.is_some());
    }
}
