//! How to install the official programs of password managers.

use crate::platform::{Os, Platform};
use crate::recipes::{opt, EngineRecipe, InstallOption, RecipeId};

fn brew(command: &'static str) -> InstallOption {
    opt("brew", "Homebrew", command, "brew", false, None)
}

fn winget(package: &str) -> InstallOption {
    let command = format!(
        "winget install --id {package} -e --accept-source-agreements --accept-package-agreements"
    );
    opt("winget", "WinGet", command, "winget", false, None)
}

/// From the distribution, its own package manager first.
fn packages(platform: &Platform, package: &str) -> Vec<InstallOption> {
    let distro = platform.linux.clone().unwrap_or_default();
    let mut options = [
        ("apt", "apt install", "debian"),
        ("dnf", "dnf install", "fedora"),
        ("pacman", "pacman -S", "arch"),
    ];
    options.sort_by_key(|(_, _, family)| !distro.is(family));
    options
        .map(|(id, install, _)| opt(id, id, format!("sudo {install} {package}"), id, true, None))
        .into()
}

pub(crate) fn recipe(id: RecipeId, platform: &Platform) -> EngineRecipe {
    let os = platform.os;
    let mut unsupported_reason = None;
    let (display_name, docs_url, install) = match id {
        RecipeId::OnePassword => (
            "1Password CLI",
            "https://developer.1password.com/docs/cli/get-started/",
            match os {
                Os::MacOs => vec![brew("brew install --cask 1password-cli")],
                Os::Windows => vec![winget("AgileBits.1Password.CLI")],
                // 1Password has packages, but they need its own repository.
                Os::Linux => vec![],
            },
        ),
        RecipeId::KeePassXc => (
            "KeePassXC",
            "https://keepassxc.org/download/",
            match os {
                Os::MacOs => vec![brew("brew install --cask keepassxc")],
                Os::Windows => vec![winget("KeePassXCTeam.KeePassXC")],
                Os::Linux => packages(platform, "keepassxc"),
            },
        ),
        RecipeId::LastPass => (
            "LastPass CLI",
            "https://github.com/lastpass/lastpass-cli#installing-on-linux",
            match os {
                Os::MacOs => vec![brew("brew install lastpass-cli")],
                Os::Windows => {
                    unsupported_reason = Some("LastPass has no such program for Windows.");
                    vec![]
                }
                Os::Linux => {
                    let mut options = packages(platform, "lastpass-cli");
                    options.push(brew("brew install lastpass-cli"));
                    options
                }
            },
        ),
        RecipeId::ProtonPass => (
            "Proton Pass CLI",
            "https://protonpass.github.io/pass-cli/get-started/installation/",
            match os {
                Os::Windows => vec![winget("Proton.ProtonPass.CLI")],
                Os::MacOs | Os::Linux => vec![
                    brew("brew install proton-pass-cli"),
                    opt(
                        "script",
                        "Installer script of Proton",
                        "curl -fsSL https://proton.me/download/pass-cli/install.sh | bash",
                        "curl",
                        false,
                        None,
                    ),
                ],
            },
        ),
        RecipeId::Keeper => (
            "Keeper Commander",
            "https://docs.keeper.io/en/keeperpam/commander-cli/commander-installation-setup",
            match os {
                Os::Windows => vec![winget("KeeperSecurity.Commander")],
                Os::MacOs | Os::Linux => vec![
                    brew("brew install keeper-commander"),
                    opt(
                        "uv",
                        "uv",
                        "uv tool install keepercommander",
                        "uv",
                        false,
                        None,
                    ),
                ],
            },
        ),
        // Bitwarden. `recipes::recipe` sends nothing else here.
        _ => (
            "Bitwarden CLI",
            "https://bitwarden.com/help/cli/#download-and-install",
            vec![
                match os {
                    Os::Windows => winget("Bitwarden.CLI"),
                    Os::MacOs | Os::Linux => brew("brew install bitwarden-cli"),
                },
                opt(
                    "npm",
                    "npm",
                    "npm install -g @bitwarden/cli",
                    "npm",
                    false,
                    None,
                ),
            ],
        ),
    };
    EngineRecipe {
        id,
        display_name,
        binaries: vec![id.as_str()],
        requires: vec![],
        install,
        docs_url,
        unsupported_reason,
        allow_own_binary: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::{parse_os_release, Arch};

    const ALL: [RecipeId; 6] = [
        RecipeId::Bitwarden,
        RecipeId::OnePassword,
        RecipeId::KeePassXc,
        RecipeId::LastPass,
        RecipeId::ProtonPass,
        RecipeId::Keeper,
    ];

    fn platform(os: Os, release: Option<&str>) -> Platform {
        Platform {
            os,
            arch: Arch::X86_64,
            linux: release.map(parse_os_release),
        }
    }

    #[test]
    fn each_can_be_installed_with_a_click() {
        for id in ALL {
            assert_eq!(RecipeId::parse(id.as_str()), Some(id));
            let name = serde_json::to_value(id).unwrap();
            assert_eq!(name, id.as_str());
            for os in [Os::MacOs, Os::Windows] {
                let recipe = recipe(id, &platform(os, None));
                let clicked = recipe.install.first().is_some_and(InstallOption::runnable);
                assert_ne!(clicked, recipe.unsupported_reason.is_some(), "{id:?}");
            }
        }
    }

    #[test]
    fn linux_has_its_own_package_manager_first() {
        for (release, first) in [
            ("ID=ubuntu\nID_LIKE=debian\n", "sudo apt install keepassxc"),
            ("ID=fedora\n", "sudo dnf install keepassxc"),
            ("ID=arch\n", "sudo pacman -S keepassxc"),
        ] {
            let recipe = recipe(RecipeId::KeePassXc, &platform(Os::Linux, Some(release)));
            assert_eq!(recipe.install[0].command.as_deref(), Some(first));
            assert!(recipe.install.iter().all(|option| !option.runnable()));
        }
    }
}
