//! Git plumbing for private, checkout-free repositories.
use std::{
    io::{self, Write},
    path::Path,
    process::{Command, Output, Stdio},
    thread,
};

/// Do not inherit another repository, index, Git configuration injection, or
/// tracing. Keep the user's ordinary SSH agent and credential-helper setup.
pub(super) fn run(repo: &Path, args: &[&str], input: Option<&[u8]>) -> io::Result<Output> {
    let mut command = Command::new("git");
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy().to_ascii_uppercase();
        if name.starts_with("GIT_") {
            command.env_remove(key);
        }
    }
    command
        .current_dir(repo)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes")
        .env("GIT_LITERAL_PATHSPECS", "1")
        .env("LC_ALL", "C")
        .args([
            "-c",
            "core.hooksPath=",
            "-c",
            "commit.gpgSign=false",
            "-c",
            "protocol.ext.allow=never",
            "-c",
            "protocol.file.allow=never",
            "-c",
            "protocol.ssh.allow=always",
            "-c",
            "protocol.https.allow=always",
            "-c",
            "protocol.allow=never",
            "-c",
            "http.sslVerify=true",
            "-c",
            "fetch.recurseSubmodules=false",
            "-c",
            "push.recurseSubmodules=no",
            "-c",
            "push.followTags=false",
            "-c",
            "gc.auto=0",
        ]);
    #[cfg(test)]
    command.args([
        "-c",
        "protocol.file.allow=always",
        "-c",
        "user.name=Drawing Test",
        "-c",
        "user.email=drawings@example.invalid",
    ]);
    if args.first() != Some(&"clone") {
        command.arg("--git-dir=.");
    }
    let mut child = command
        .args(args)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;

    // Read output concurrently with stdin, including when Git rejects input.
    thread::scope(|scope| {
        let writer = input.map(|bytes| {
            let mut stdin = child.stdin.take().expect("piped stdin");
            scope.spawn(move || stdin.write_all(bytes))
        });
        let output = child.wait_with_output()?;
        if let Some(writer) = writer {
            let written = writer.join().expect("stdin writer");
            if output.status.success() {
                written?;
            }
        }
        Ok(output)
    })
}
