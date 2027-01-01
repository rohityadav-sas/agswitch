#![cfg(target_os = "linux")]

use std::{
    fs,
    os::unix::fs::symlink,
    path::PathBuf,
    process::{Command, Output},
};

struct Sandbox(PathBuf);

impl Sandbox {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "ag-uninstall-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        fs::copy(env!("CARGO_BIN_EXE_ag"), root.join("ag")).unwrap();
        Self(root)
    }

    fn run(&self, args: &[&str]) -> Output {
        let mut cmd = Command::new(self.0.join("ag"));
        cmd.env_clear()
            .env("HOME", &self.0)
            .env("PATH", &self.0)
            // Never contact the developer's login keyring, even on a failed test.
            .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/dev/null")
            .args(args);
        // A sibling test can fork during fs::copy, briefly inheriting its
        // writable descriptor until exec closes it. Retry only failed spawns.
        for _ in 0..10 {
            match cmd.output() {
                Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                    std::thread::sleep(std::time::Duration::from_millis(10))
                }
                result => return result.unwrap(),
            }
        }
        cmd.output().unwrap()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn help_and_invalid_forms_are_non_destructive() {
    let t = Sandbox::new();
    for args in [
        &["--help"][..],
        &["help", "uninstall"],
        &["uninstall", "--purge", "--help"],
    ] {
        let out = t.run(args);
        assert!(out.status.success());
        assert!(String::from_utf8_lossy(&out.stdout).contains("--purge"));
    }
    for args in [
        &["--purge"][..],
        &["uninstall", "-p"],
        &["uninstall", "--purge", "extra"],
        &["uninstall", "--purge", "--purge"],
    ] {
        assert!(!t.run(args).status.success());
    }
    assert_eq!(fs::read_dir(&t.0).unwrap().count(), 1);
}

#[test]
fn default_uninstall_is_offline_and_preserves_accounts_and_config() {
    let t = Sandbox::new();
    let alias = t.0.join("agswitch");
    symlink("ag", &alias).unwrap();
    let files = [
        ".config/agswitch/config.json",
        ".local/share/agswitch/accounts.json",
        ".cache/agswitch/state.json",
    ];
    for name in files {
        let p = t.0.join(name);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, b"preserve").unwrap();
    }
    assert!(t.run(&["uninstall"]).status.success());
    assert!(!t.0.join("ag").exists());
    assert!(!alias.is_symlink());
    for name in files {
        assert_eq!(fs::read(t.0.join(name)).unwrap(), b"preserve");
    }
}

#[test]
fn unrelated_alias_survives() {
    let t = Sandbox::new();
    let alias = t.0.join("agswitch");
    symlink("other", &alias).unwrap();
    assert!(t.run(&["uninstall"]).status.success());
    assert_eq!(fs::read_link(alias).unwrap(), PathBuf::from("other"));
}

#[test]
fn keyring_failure_keeps_installation_and_accounts_for_retry() {
    let t = Sandbox::new();
    let path = t.0.join(".local/share/agswitch/accounts.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, b"preserve").unwrap();
    let out = t.run(&["uninstall", "--purge"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("keyring"));
    assert_eq!(fs::read(path).unwrap(), b"preserve");
    assert!(t.run(&["--version"]).status.success());
}

#[test]
fn purge_rejects_linked_data_directory_before_touching_keyring() {
    let t = Sandbox::new();
    fs::create_dir(t.0.join(".config")).unwrap();
    symlink(&t.0, t.0.join(".config/agswitch")).unwrap();
    let out = t.run(&["uninstall", "--purge"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("linked directory"));
    assert!(t.0.join("ag").exists());
}
