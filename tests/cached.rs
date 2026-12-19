use serde_json::{Value, json};
use std::{fs, process::Command};

#[test]
fn offline_json_uses_only_local_files_and_preserves_account_numbers() {
    let root = std::env::temp_dir().join(format!(
        "agswitch-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let dir = root.join("agswitch");
    fs::create_dir_all(&dir).unwrap();
    let run = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ag"));
        for key in [
            "HOME",
            "XDG_DATA_HOME",
            "XDG_CACHE_HOME",
            "XDG_CONFIG_HOME",
            "APPDATA",
            "LOCALAPPDATA",
        ] {
            cmd.env(key, &root);
        }
        let out = cmd.args(["--cached", "--json", "-s"]).output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    assert_eq!(run(), json!([]));
    fs::write(
        dir.join("accounts.json"),
        json!({"accounts":[
            {"email":"a@example.com","order":0,"credential_sha256":"private-hash"},
            {"email":"b@example.com","order":1}
        ]})
        .to_string(),
    )
    .unwrap();
    fs::write(dir.join("state.json"),json!({"last_active":"B@example.com","accounts":{
        "b@example.com":{"quota":{"groups":[{"name":"Gemini","buckets":[{"name":"Weekly","id":"wk","remaining":0.8}]}]}}
    }}).to_string()).unwrap();
    fs::write(dir.join("config.json"), "invalid config should be ignored").unwrap();
    let rows = run();
    assert_eq!(rows[0]["number"], 2);
    assert_eq!(rows[0]["active"], true);
    assert_eq!(rows[0]["reauth_required"], false);
    assert!(rows[0]["error"].is_null());
    assert_eq!(rows[1]["email"], "a@example.com");
    assert!(!rows.to_string().contains("private-hash"));
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 3);
    fs::remove_dir_all(root).unwrap();
}
