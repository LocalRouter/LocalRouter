//! Windows: an entry in the user's `Run` key, which starts the program at
//! login. A task at logon would restart it after a crash, but creating one
//! can need administrator rights.

use crate::Service;

pub(crate) fn name(service: &Service) -> String {
    format!("LocalRouter Server{}", service.suffix)
}

/// The arguments are ours and contain no quotes.
pub(crate) fn command_line(service: &Service) -> String {
    let mut line = format!("\"{}\"", service.program.display());
    for arg in &service.args {
        line.push(' ');
        if arg.contains(' ') {
            line.push_str(&format!("\"{arg}\""));
        } else {
            line.push_str(arg);
        }
    }
    line
}

#[cfg(windows)]
pub(crate) use run_key::RunKey;

#[cfg(windows)]
mod run_key {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    use winreg::enums::{HKEY_CURRENT_USER, KEY_SET_VALUE};
    use winreg::RegKey;

    use super::{command_line, name};
    use crate::{stop, Manager, Service};

    pub(crate) struct RunKey;

    const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    /// Where the Task Manager notes that the user turned an entry off.
    const APPROVED: &str =
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";

    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

    fn delete(key: &str, name: &str) -> std::io::Result<()> {
        let deleted = RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey_with_flags(key, KEY_SET_VALUE)
            .and_then(|key| key.delete_value(name));
        match deleted {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    impl Manager for RunKey {
        fn registered(service: &Service) -> Option<String> {
            let run = RegKey::predef(HKEY_CURRENT_USER).open_subkey(RUN).ok()?;
            run.get_value(name(service)).ok()
        }

        fn registration(service: &Service) -> String {
            command_line(service)
        }

        fn register(service: &Service) -> Result<(), String> {
            RegKey::predef(HKEY_CURRENT_USER)
                .create_subkey(RUN)
                .and_then(|(run, _)| run.set_value(name(service), &command_line(service)))
                .and_then(|()| delete(APPROVED, &name(service)))
                .map_err(|e| format!("Cannot start the service at login: {e}"))
        }

        fn unregister(service: &Service) -> Result<(), String> {
            delete(APPROVED, &name(service))
                .and_then(|()| delete(RUN, &name(service)))
                .map_err(|e| format!("Cannot remove the service from what starts at login: {e}"))
        }

        fn start(service: &Service) -> Result<(), String> {
            Command::new(&service.program)
                .args(&service.args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
                .spawn()
                .map(drop)
                .map_err(|e| format!("Cannot start {}: {e}", service.program.display()))
        }

        fn stop(service: &Service) -> Result<(), String> {
            stop::request(&service.stop_file)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_with_spaces_is_one_program() {
        let service = Service {
            program: r"C:\Program Files\LocalRouter\localrouter.exe".into(),
            args: vec!["--server".into(), "--env".into(), "A=b c".into()],
            ..crate::example()
        };
        assert_eq!(
            command_line(&service),
            r#""C:\Program Files\LocalRouter\localrouter.exe" --server --env "A=b c""#
        );
        assert_eq!(name(&service), "LocalRouter Server-dev");
    }
}
