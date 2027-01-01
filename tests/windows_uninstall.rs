#![cfg(windows)]
use std::{fs, process::Command, time::Duration};

#[test]
fn uninstall_portable_copy_preserves_data_and_neighbors() {
    let root = std::env::temp_dir().join(format!("ag uninstall ü {}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let bin = root.join("shared bin");
    fs::create_dir(&bin).unwrap();
    let exe = bin.join("ag.exe");
    fs::copy(env!("CARGO_BIN_EXE_ag"), &exe).unwrap();
    let neighbor = bin.join("agswitch.exe");
    fs::write(&neighbor, b"unrelated").unwrap();
    let data = root.join("agswitch");
    fs::create_dir(&data).unwrap();
    let config = data.join("config.json");
    fs::write(&config, b"{}").unwrap();
    let run = |args: &[&str]| {
        Command::new(&exe)
            .args(args)
            .env("APPDATA", &root)
            .env("LOCALAPPDATA", &root)
            .env("USERPROFILE", &root)
            .output()
            .unwrap()
    };
    assert!(run(&["uninstall", "--help"]).status.success());
    assert!(!run(&["uninstall", "--purge"]).status.success());
    assert!(exe.exists());
    let out = run(&["uninstall"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!exe.exists());
    for _ in 0..100 {
        if fs::read_dir(&bin).unwrap().count() == 1 {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(fs::read_dir(&bin).unwrap().count(), 1);
    assert_eq!(fs::read(&neighbor).unwrap(), b"unrelated");
    assert_eq!(fs::read(&config).unwrap(), b"{}");
    fs::remove_dir_all(root).unwrap();
}
