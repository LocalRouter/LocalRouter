//! Linux: a systemd user unit in `~/.config/systemd/user`.

use crate::Service;

pub(crate) fn unit(service: &Service) -> String {
    format!("localrouter-server{}.service", service.suffix)
}

/// As one word in a unit file. `%` starts a specifier there, and `$` a
/// variable in arguments, but not in the path of the program.
fn quoted(text: &str, argument: bool) -> String {
    let mut quoted = String::from("\"");
    for c in text.chars() {
        match c {
            '"' | '\\' => quoted.extend(['\\', c]),
            '%' => quoted.push_str("%%"),
            '$' if argument => quoted.push_str("$$"),
            c => quoted.push(c),
        }
    }
    quoted.push('"');
    quoted
}

pub(crate) fn definition(service: &Service) -> String {
    let program = service.program.to_string_lossy();
    let command = std::iter::once(quoted(&program, false))
        .chain(service.args.iter().map(|arg| quoted(arg, true)))
        .collect::<Vec<_>>()
        .join(" ");
    let environment: String = service
        .env
        .iter()
        .map(|(name, value)| {
            format!(
                "Environment={}\n",
                quoted(&format!("{name}={value}"), false)
            )
        })
        .collect();
    format!(
        "\
# Written by the LocalRouter app (Settings > Servers), which overwrites changes.

[Unit]
Description=LocalRouter server
Documentation=https://github.com/LocalRouter/LocalRouter/blob/master/docs/REMOTE_SERVER.md

[Service]
ExecStart={command}
WorkingDirectory=~
{environment}
Restart=on-failure
RestartSec=5

# The server stops its MCP servers and coding agents itself. Whatever is left
# after it exits, or after the timeout, is killed.
KillMode=mixed
TimeoutStopSec=60
# A coding agent or model that runs out of memory does not end the server.
OOMPolicy=continue
LimitNOFILE=65536

[Install]
WantedBy=default.target
"
    )
}

#[cfg(target_os = "linux")]
pub(crate) use user_unit::Systemd;

#[cfg(target_os = "linux")]
mod user_unit {
    use std::path::PathBuf;

    use super::{definition, unit};
    use crate::{home, remove_file, run, write, Manager, Service};

    pub(crate) struct Systemd;

    fn path(service: &Service) -> Result<PathBuf, String> {
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .map_or_else(|| home().map(|home| home.join(".config")), Ok)?;
        Ok(config.join("systemd/user").join(unit(service)))
    }

    fn systemctl(args: &[&str]) -> Result<(), String> {
        run("systemctl", &[&["--user"], args].concat()).map(drop)
    }

    impl Manager for Systemd {
        fn registered(service: &Service) -> Option<String> {
            std::fs::read_to_string(path(service).ok()?).ok()
        }

        fn registration(service: &Service) -> String {
            definition(service)
        }

        fn register(service: &Service) -> Result<(), String> {
            write(&path(service)?, &definition(service))?;
            systemctl(&["daemon-reload"])?;
            systemctl(&["enable", &unit(service)])
        }

        fn unregister(service: &Service) -> Result<(), String> {
            let unit = unit(service);
            // Its links must go even if systemd does not answer.
            let disabled = systemctl(&["disable", &unit]);
            remove_file(&path(service)?)?;
            let _ = systemctl(&["reset-failed", &unit]);
            disabled.and(systemctl(&["daemon-reload"]))
        }

        fn start(service: &Service) -> Result<(), String> {
            // It may have failed too often to be started again.
            let _ = systemctl(&["reset-failed", &unit(service)]);
            systemctl(&["start", &unit(service)])
        }

        fn stop(service: &Service) -> Result<(), String> {
            if Self::registered(service).is_none() {
                return Ok(());
            }
            systemctl(&["stop", &unit(service)])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_are_single_words_without_expansion() {
        let service = Service {
            program: "/home/a b/50% $HOME/LocalRouter.AppImage".into(),
            args: vec!["--server".into(), "$x".into()],
            ..crate::example()
        };
        let text = definition(&service);
        assert!(text.contains(
            "\nExecStart=\"/home/a b/50%% $HOME/LocalRouter.AppImage\" \"--server\" \"$$x\"\n"
        ));
        assert!(text.contains("\nEnvironment=\"LOCALROUTER_ENV=de\\\"v 100%%\"\n"));
        assert_eq!(unit(&service), "localrouter-server-dev.service");
    }
}
