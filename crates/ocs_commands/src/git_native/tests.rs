use super::*;
use std::process::Command;

struct Fixture {
    _temp: tempfile::TempDir,
    root: std::path::PathBuf,
    remote: std::path::PathBuf,
    clone: std::path::PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("private");
        let remote = temp.path().join("remote");
        let clone = temp.path().join("clone");
        git(
            temp.path(),
            &[
                "init",
                "--bare",
                "--initial-branch=drawings",
                remote.to_str().unwrap(),
            ],
        );
        git(
            temp.path(),
            &["clone", remote.to_str().unwrap(), clone.to_str().unwrap()],
        );
        Self {
            _temp: temp,
            root,
            remote,
            clone,
        }
    }

    fn change(&self, name: &str, bytes: &[u8]) {
        fs::write(self.clone.join(name), bytes).unwrap();
        git(&self.clone, &["add", "--", name]);
        git(&self.clone, &["commit", "-m", "Remote edit"]);
        git(&self.clone, &["push", "origin", "HEAD:drawings"]);
    }

    fn call(&self, op: &str, mut fields: Value) -> Value {
        fields["op"] = json!(op);
        fields["url"] = json!(self.remote);
        serde_json::from_str(&encode(dispatch(&fields.to_string(), &self.root))).unwrap()
    }

    fn read(&self, path: &str) -> Value {
        self.call("read", json!({"path":path}))
    }

    fn save(&self, path: &str, data: &[u8], version: &Value) -> Value {
        self.call("save", json!({"path":path,"data":STANDARD.encode(data),"version":version,"message":"Drawing edit"}))
    }
}

fn git(dir: &Path, args: &[&str]) -> Vec<u8> {
    let out = Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=Remote Test",
            "-c",
            "user.email=remote@example.invalid",
            "-c",
            "commit.gpgSign=false",
            "-c",
            "protocol.file.allow=always",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

#[test]
fn replay_unrelated_edits_and_read_history() {
    let fix = Fixture::new();
    fix.change("a.dwg", b"original");
    assert_eq!(fix.call("list", json!({}))["branch"], "drawings");
    let initial = fix.read("a.dwg");
    let original_revision =
        fix.call("history", json!({"path":"a.dwg"}))["revisions"][0]["id"].clone();
    fix.change("notes.txt", b"unrelated");
    let saved = fix.save("a.dwg", b"\0\xffnew", &initial["version"]);
    assert_eq!(saved["state"], "synced", "{saved}");
    assert_eq!(
        git(&fix.remote, &["show", "drawings:notes.txt"]),
        b"unrelated"
    );
    assert_eq!(git(&fix.remote, &["show", "drawings:a.dwg"]), b"\0\xffnew");
    assert_eq!(
        git(
            &fix.remote,
            &[
                "diff-tree",
                "--no-commit-id",
                "--name-only",
                "-r",
                "drawings"
            ]
        ),
        b"a.dwg\n"
    );
    assert_eq!(
        fix.call("historical", json!({"path":"a.dwg","id":original_revision}))["data"],
        initial["data"]
    );
    assert_eq!(
        fix.call("history", json!({"path":"a.dwg"}))["revisions"][0]["message"],
        "Drawing edit"
    );
    assert_eq!(
        fix.save("a.dwg", b"stale", &initial["version"])["ok"],
        false
    );
    assert_eq!(fix.call("list", json!({}))["paths"], json!(["a.dwg"]));
}

#[test]
fn conflict_copy_and_explicit_canonical_recovery() {
    let fix = Fixture::new();
    fix.change("a.dwg", b"original");
    let initial = fix.read("a.dwg");
    fix.change("a.dwg", b"canonical");
    let saved = fix.save("a.dwg", b"local", &initial["version"]);
    assert_eq!(saved["state"], "conflict", "{saved}");
    let cached = fix.read("a.dwg");
    assert_eq!(cached["data"], STANDARD.encode(b"local"));
    assert_eq!(cached["state"], "conflict");
    assert!(cached["detail"].is_string());
    assert_eq!(fix.call("list", json!({}))["state"], "conflict");
    assert_eq!(fix.call("sync", json!({}))["state"], "conflict");
    let copy = fix.save("copy.dwg", b"local", &json!(""));
    assert_eq!(copy["state"], "synced", "{copy}");
    assert_eq!(git(&fix.remote, &["show", "drawings:a.dwg"]), b"canonical");
    assert_eq!(git(&fix.remote, &["show", "drawings:copy.dwg"]), b"local");
    let canonical = fix.call("read", json!({"path":"a.dwg","remote":true}));
    assert_eq!(canonical["data"], STANDARD.encode(b"canonical"));
    assert_eq!(
        fix.call("sync", json!({"use_remote":true}))["state"],
        "synced"
    );
    assert_eq!(fix.read("a.dwg")["version"], canonical["version"]);
    let saved = fix.save("a.dwg", b"continued", &canonical["version"]);
    assert_eq!(saved["state"], "synced", "{saved}");
    assert_eq!(git(&fix.remote, &["show", "drawings:a.dwg"]), b"continued");
}

#[test]
fn offline_save_survives_restart_and_retries() {
    let fix = Fixture::new();
    fix.change("a.dwg", b"original");
    let initial = fix.read("a.dwg");
    let moved = fix.remote.with_extension("offline");
    fs::rename(&fix.remote, &moved).unwrap();
    let saved = fix.save("a.dwg", b"offline", &initial["version"]);
    assert_eq!(saved["state"], "pending", "{saved}");
    assert_eq!(fix.read("a.dwg")["data"], STANDARD.encode(b"offline"));
    assert_eq!(fix.read("a.dwg")["state"], "pending");
    assert_eq!(fix.call("list", json!({}))["state"], "pending");
    fs::rename(moved, &fix.remote).unwrap();
    assert_eq!(fix.call("sync", json!({}))["state"], "synced");
    assert_eq!(git(&fix.remote, &["show", "drawings:a.dwg"]), b"offline");
}

#[test]
fn rejects_unsafe_inputs() {
    for path in [
        "../a.dwg",
        "/a.dwg",
        "sub/.GiT/a.dwg",
        "a//b.dwg",
        "C:\\a.dwg",
        "a.dwg\n",
    ] {
        assert!(!safe_path(path), "{path:?}");
    }
    for url in [
        "ext::sh -c x",
        "http://example.invalid/a",
        "https://user:token@example.invalid/a",
        "ssh://user:password@example.invalid/a",
        "https://example.invalid/a?token=x",
        "--upload-pack=x",
    ] {
        assert!(validate_url(url).is_err(), "{url}");
    }
    for url in [
        "git@example.invalid:team/drawings.git",
        "ssh://git@example.invalid:2222/team/drawings.git",
        "https://example.invalid/team/drawings.git",
    ] {
        assert!(validate_url(url).is_ok(), "{url}");
    }
}

#[test]
fn empty_remote_uses_its_unborn_default_branch() {
    let fix = Fixture::new();
    let list = fix.call("list", json!({}));
    assert_eq!(list["paths"], json!([]), "{list}");
    assert_eq!(list["branch"], "drawings", "{list}");
    let save = fix.save("new.dwg", b"first", &json!(""));
    assert_eq!(save["state"], "synced", "{save}");
    assert_eq!(git(&fix.remote, &["show", "drawings:new.dwg"]), b"first");
}

#[test]
fn rejected_push_is_pending_until_retry_succeeds() {
    let fix = Fixture::new();
    fix.change("a.dwg", b"original");
    let initial = fix.read("a.dwg");
    git(
        &fix.remote,
        &["config", "receive.hideRefs", "refs/heads/drawings"],
    );
    let saved = fix.save("a.dwg", b"rejected", &initial["version"]);
    assert_eq!(saved["state"], "pending", "{saved}");
    assert_eq!(git(&fix.remote, &["show", "drawings:a.dwg"]), b"original");
    git(&fix.remote, &["config", "--unset", "receive.hideRefs"]);
    assert_eq!(fix.call("sync", json!({}))["state"], "synced");
    assert_eq!(git(&fix.remote, &["show", "drawings:a.dwg"]), b"rejected");
}
