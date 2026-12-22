//! macOS: an agent in `~/Library/LaunchAgents`.

use crate::Service;

pub(crate) fn label(service: &Service) -> String {
    format!("ai.localrouter.server{}", service.suffix)
}

fn escaped(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub(crate) fn definition(service: &Service) -> String {
    let string = |text: &str| format!("    <string>{}</string>\n", escaped(text));
    let program = service.program.to_string_lossy();
    let arguments: String = std::iter::once(program.as_ref())
        .chain(service.args.iter().map(String::as_str))
        .map(string)
        .collect();
    let environment: String = service
        .env
        .iter()
        .map(|(name, value)| format!("    <key>{}</key>\n{}", escaped(name), string(value)))
        .collect();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<!-- Written by the LocalRouter app (Settings > Servers), which overwrites changes. -->
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{label}</string>
  <key>ProgramArguments</key>
  <array>
{arguments}  </array>
  <key>EnvironmentVariables</key>
  <dict>
{environment}  </dict>
  <!-- Named in System Settings, Login Items. -->
  <key>AssociatedBundleIdentifiers</key>
  <string>ai.localrouter.app</string>
  <key>RunAtLoad</key>
  <true/>
  <!-- Restart after a crash, not after a normal exit. -->
  <key>KeepAlive</key>
  <dict>
    <key>SuccessfulExit</key>
    <false/>
  </dict>
  <!-- Time to stop MCP servers and coding agents. -->
  <key>ExitTimeOut</key>
  <integer>60</integer>
  <!-- Otherwise launchd slows down the server and the models it runs. -->
  <key>ProcessType</key>
  <string>Interactive</string>
  <!-- launchd allows 256 open files by default. -->
  <key>SoftResourceLimits</key>
  <dict>
    <key>NumberOfFiles</key>
    <integer>8192</integer>
  </dict>
</dict>
</plist>
"#,
        label = escaped(&label(service)),
    )
}

#[cfg(target_os = "macos")]
pub(crate) use agent::Launchd;

#[cfg(target_os = "macos")]
mod agent {
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    use super::{definition, label};
    use crate::{home, remove_file, run, write, Manager, Service};

    pub(crate) struct Launchd;

    /// A little longer than the agent may take to exit.
    const STOP_WAIT: Duration = Duration::from_secs(70);

    fn path(service: &Service) -> Result<PathBuf, String> {
        let agents = home()?.join("Library/LaunchAgents");
        Ok(agents.join(format!("{}.plist", label(service))))
    }

    /// The login session of the user, which has the keychain.
    fn domain() -> String {
        // SAFETY: has no preconditions and cannot fail.
        format!("gui/{}", unsafe { libc::getuid() })
    }

    fn target(service: &Service) -> String {
        format!("{}/{}", domain(), label(service))
    }

    fn is_loaded(service: &Service) -> bool {
        run("/bin/launchctl", &["print", &target(service)]).is_ok()
    }

    impl Manager for Launchd {
        fn registered(service: &Service) -> Option<String> {
            std::fs::read_to_string(path(service).ok()?).ok()
        }

        fn registration(service: &Service) -> String {
            definition(service)
        }

        fn register(service: &Service) -> Result<(), String> {
            write(&path(service)?, &definition(service))
        }

        fn unregister(service: &Service) -> Result<(), String> {
            remove_file(&path(service)?)
        }

        fn start(service: &Service) -> Result<(), String> {
            let target = target(service);
            if is_loaded(service) {
                return run("/bin/launchctl", &["kickstart", &target]).map(drop);
            }
            // Fails to load otherwise after it was turned off in System
            // Settings.
            run("/bin/launchctl", &["enable", &target])?;
            let path = path(service)?;
            let path = path.to_string_lossy();
            run("/bin/launchctl", &["bootstrap", &domain(), &path]).map(drop)
        }

        fn stop(service: &Service) -> Result<(), String> {
            if !is_loaded(service) {
                return Ok(());
            }
            let result = run("/bin/launchctl", &["bootout", &target(service)]);
            // It reports an error while the program is still stopping, and
            // the label cannot be used again before that is done.
            let deadline = Instant::now() + STOP_WAIT;
            while is_loaded(service) {
                if Instant::now() > deadline {
                    return Err(result
                        .err()
                        .unwrap_or_else(|| "The service does not stop".into()));
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_definition_is_a_valid_property_list() {
        let text = definition(&crate::example());
        assert!(text.contains("<string>ai.localrouter.server-dev</string>"));
        assert!(text.contains("/Applications/Local &amp; Router.app/Contents/MacOS/localrouter<"));
        assert!(text.contains("<string>--server</string>"));

        #[cfg(target_os = "macos")]
        {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("agent.plist");
            std::fs::write(&file, text).unwrap();
            let path = file.to_string_lossy();
            let program = crate::run(
                "/usr/bin/plutil",
                &["-extract", "ProgramArguments.0", "raw", &path],
            );
            assert_eq!(program.unwrap(), crate::example().program.to_string_lossy());
            let variable = crate::run(
                "/usr/bin/plutil",
                &[
                    "-extract",
                    "EnvironmentVariables.LOCALROUTER_ENV",
                    "raw",
                    &path,
                ],
            );
            assert_eq!(variable.unwrap(), "de\"v 100%");
        }
    }
}
