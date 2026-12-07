use super::{git, oid, private_dir, safe_path, Result, STANDARD};
use base64::Engine;
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    process::Output,
};

const LOCAL: &str = "refs/ocs/local";
const BASE: &str = "refs/ocs/base";
const FETCHED: &str = "refs/ocs/fetched";

pub(super) enum State {
    Synced,
    Pending(String),
    Conflict(String),
}

impl State {
    pub(super) fn json(self) -> Value {
        match self {
            Self::Synced => json!({"state":"synced"}),
            Self::Pending(detail) => json!({"state":"pending","detail":detail}),
            Self::Conflict(detail) => json!({"state":"conflict","detail":detail}),
        }
    }
}

pub(super) struct Repository<'a> {
    dir: PathBuf,
    url: &'a str,
}

#[derive(PartialEq, Eq)]
struct Entry {
    mode: String,
    id: String,
}

impl Entry {
    fn regular(&self) -> bool {
        matches!(self.mode.as_str(), "100644" | "100755")
    }
}

impl<'a> Repository<'a> {
    pub(super) fn open(workspace: &Path, url: &'a str) -> Result<Self> {
        let repo = Self {
            dir: workspace.join("objects.git"),
            url,
        };
        private_dir(&repo.dir)?;
        if !repo.dir.join("HEAD").is_file() {
            // Git's clone handshake discovers the unborn default branch when
            // advertised, and initializes the remote's object hash format.
            repo.git(
                &[
                    "clone",
                    "--bare",
                    "--no-local",
                    "--no-tags",
                    "--template=",
                    "--",
                    url,
                    ".",
                ],
                None,
                "Cannot clone the remote into the private Git workspace",
            )?;
        }
        Ok(repo)
    }

    fn run(&self, args: &[&str], input: Option<&[u8]>) -> Result<Output> {
        git::run(&self.dir, args, input).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                "Installed Git was not found".into()
            } else {
                "Could not run installed Git".into()
            }
        })
    }

    fn git(&self, args: &[&str], input: Option<&[u8]>, action: &str) -> Result<Vec<u8>> {
        let out = self.run(args, input)?;
        if out.status.success() {
            Ok(out.stdout)
        } else {
            // Remote/helper diagnostics may contain credentials. Only surface
            // coarse, locally authored messages.
            let stderr = String::from_utf8_lossy(&out.stderr);
            let hint = if stderr.contains("Author identity unknown")
                || stderr.contains("empty ident name")
            {
                " (configure Git user.name and user.email)"
            } else if stderr.contains("Authentication failed")
                || stderr.contains("Permission denied")
                || stderr.contains("could not read Username")
            {
                " (check configured Git credentials or SSH agent)"
            } else if stderr.contains("Host key verification failed") {
                " (check the SSH host key in known_hosts)"
            } else {
                ""
            };
            Err(format!("{action}{hint}"))
        }
    }

    fn text(&self, args: &[&str], input: Option<&[u8]>, action: &str) -> Result<String> {
        String::from_utf8(self.git(args, input, action)?)
            .map(|value| value.trim_end_matches('\n').to_owned())
            .map_err(|_| format!("{action} (invalid Git output)"))
    }

    fn resolve(&self, name: &str) -> Result<Option<String>> {
        let out = self.run(&["show-ref", "--verify", "--hash", name], None)?;
        if out.status.code() == Some(128) || out.status.code() == Some(1) {
            return Ok(None);
        }
        if !out.status.success() {
            return Err("Cannot resolve Git reference".into());
        }
        let id = String::from_utf8_lossy(&out.stdout).trim_end().to_owned();
        if !oid(&id) {
            return Err("Invalid Git reference".into());
        }
        Ok(Some(id))
    }

    pub(super) fn branch(&self) -> Result<String> {
        let target = self.text(
            &["symbolic-ref", "HEAD"],
            None,
            "Cannot read workspace branch",
        )?;
        target
            .strip_prefix("refs/ocs/branch/")
            .map(str::to_owned)
            .ok_or_else(|| "Git workspace is not connected yet".into())
    }

    fn discover(&self) -> Result<String> {
        if let Ok(branch) = self.branch() {
            return Ok(branch);
        }
        let head = self.text(
            &["symbolic-ref", "HEAD"],
            None,
            "The remote did not provide a default branch",
        )?;
        let branch = head
            .strip_prefix("refs/heads/")
            .ok_or("Invalid default branch")?;
        // Only the workspace hash and branch need to be retained. Credentials
        // are obtained by installed Git when the caller supplies the URL again.
        let cleared = self.run(
            &["config", "--local", "--unset-all", "remote.origin.url"],
            None,
        )?;
        if !cleared.status.success() && cleared.status.code() != Some(5) {
            return Err("Cannot clear the private clone URL".into());
        }
        self.git(
            &["symbolic-ref", "HEAD", &format!("refs/ocs/branch/{branch}")],
            None,
            "Cannot store the remote default branch",
        )?;
        Ok(branch.into())
    }

    fn fetch(&self, branch: &str) -> Result<Option<String>> {
        let reference = format!("refs/heads/{branch}");
        let spec = format!("+{reference}:{FETCHED}");
        let fetched = self.git(
            &[
                "fetch",
                "--no-tags",
                "--no-write-fetch-head",
                "--",
                self.url,
                &spec,
            ],
            None,
            "Cannot fetch the remote branch",
        );
        match fetched {
            Ok(_) => self
                .resolve(FETCHED)?
                .map(Some)
                .ok_or_else(|| "Fetched branch is missing".into()),
            Err(error) => {
                let out = self.run(
                    &[
                        "ls-remote",
                        "--exit-code",
                        "--heads",
                        "--",
                        self.url,
                        &reference,
                    ],
                    None,
                )?;
                if out.status.code() == Some(2) {
                    Ok(None)
                } else {
                    Err(error)
                }
            }
        }
    }

    fn update(&self, local: &str, base: Option<&str>) -> Result<()> {
        let mut commands = format!("update {LOCAL} {local}\n");
        if let Some(base) = base {
            commands.push_str(&format!("update {BASE} {base}\n"));
        }
        self.git(
            &["update-ref", "--stdin"],
            Some(commands.as_bytes()),
            "Cannot persist Git workspace references",
        )?;
        Ok(())
    }

    fn ancestor(&self, first: &str, second: &str) -> Result<bool> {
        match self
            .run(&["merge-base", "--is-ancestor", first, second], None)?
            .status
            .code()
        {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err("Cannot compare Git revisions".into()),
        }
    }

    fn entry(&self, commit: Option<&str>, path: &str) -> Result<Option<Entry>> {
        let Some(commit) = commit else {
            return Ok(None);
        };
        let bytes = self.git(
            &["ls-tree", "-z", commit, "--", path],
            None,
            "Cannot inspect drawing path",
        )?;
        if bytes.is_empty() {
            return Ok(None);
        }
        let raw = std::str::from_utf8(&bytes).map_err(|_| "Invalid Git tree entry")?;
        let (meta, name) = raw.split_once('\t').ok_or("Invalid Git tree entry")?;
        if name.strip_suffix('\0') != Some(path) {
            return Err("Unexpected Git tree entry".into());
        }
        let mut fields = meta.split(' ');
        let mode = fields.next().ok_or("Missing Git file mode")?.to_owned();
        let id = fields
            .nth(1)
            .filter(|id| oid(id))
            .ok_or("Invalid tree object ID")?
            .to_owned();
        Ok(Some(Entry { mode, id }))
    }

    fn commit(
        &self,
        parent: Option<&str>,
        path: &str,
        entry: &Entry,
        message: &[u8],
    ) -> Result<String> {
        let args = match parent {
            Some(parent) => vec!["read-tree", parent],
            None => vec!["read-tree", "--empty"],
        };
        self.git(&args, None, "Cannot prepare the drawing commit")?;
        self.git(
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &entry.mode,
                &entry.id,
                path,
            ],
            None,
            "Cannot stage the drawing path",
        )?;
        let tree = self.text(&["write-tree"], None, "Cannot write the drawing tree")?;
        let mut args = vec!["commit-tree", &tree];
        if let Some(parent) = parent {
            args.extend(["-p", parent]);
        }
        self.text(&args, Some(message), "Cannot create the drawing commit")
    }

    fn push(&self, commit: &str, branch: &str) -> Result<()> {
        let spec = format!("{commit}:refs/heads/{branch}");
        self.git(
            &["push", "--no-verify", "--porcelain", "--", self.url, &spec],
            None,
            "Cannot push the drawing commit",
        )?;
        Ok(())
    }

    pub(super) fn sync(&self, publish: bool) -> Result<State> {
        let branch = self.discover()?;
        let remote = match self.fetch(&branch) {
            Ok(remote) => remote,
            Err(error) if self.resolve(LOCAL)?.is_some() => return Ok(State::Pending(error)),
            Err(error) => return Err(error),
        };
        let local = self.resolve(LOCAL)?;
        let base = self.resolve(BASE)?;
        let Some(local) = local else {
            if let Some(remote) = remote {
                self.update(&remote, Some(&remote))?;
            }
            return Ok(State::Synced);
        };
        if let (Some(base), Some(remote)) = (base.as_deref(), remote.as_deref()) {
            if !self.ancestor(base, remote)? {
                return Ok(State::Conflict(
                    "The remote branch was rewritten. Local drawings were retained.".into(),
                ));
            }
        } else if base.is_some() {
            return Ok(State::Conflict(
                "The remote branch was removed. Local drawings were retained.".into(),
            ));
        }
        if let Some(remote) = remote.as_deref() {
            if self.ancestor(&local, remote)? {
                self.update(remote, Some(remote))?;
                return Ok(State::Synced);
            }
        }
        let mut tip = local.clone();
        if remote != base {
            let remote = remote.as_deref().ok_or("Missing remote replay base")?;
            let range = base
                .as_ref()
                .map_or_else(|| local.clone(), |base| format!("{base}..{local}"));
            let revisions = self.text(
                &["rev-list", "--reverse", &range],
                None,
                "Cannot enumerate pending drawing commits",
            )?;
            let mut parent = base.as_deref();
            tip = remote.to_owned();
            for id in revisions.lines() {
                let raw = self.git(
                    &[
                        "diff-tree",
                        "--root",
                        "--no-commit-id",
                        "--name-only",
                        "-r",
                        "-z",
                        id,
                    ],
                    None,
                    "Cannot identify a pending drawing",
                )?;
                let path = std::str::from_utf8(&raw)
                    .ok()
                    .and_then(|raw| raw.strip_suffix('\0'))
                    .filter(|path| safe_path(path))
                    .ok_or("Pending commit does not contain exactly one safe drawing path")?;
                let before = self.entry(parent, path)?;
                let desired = self
                    .entry(Some(id), path)?
                    .filter(Entry::regular)
                    .ok_or("Pending drawing is not a regular file")?;
                let current = self.entry(Some(&tip), path)?;
                if current.as_ref() != Some(&desired) {
                    if current != before {
                        return Ok(State::Conflict(format!(
                            "Remote changes to {path} conflict with the local drawing."
                        )));
                    }
                    let message = self.git(
                        &["show", "-s", "--format=%B", id],
                        None,
                        "Cannot read drawing commit message",
                    )?;
                    tip = match self.commit(Some(&tip), path, &desired, &message) {
                        Ok(tip) => tip,
                        Err(error) => {
                            return Ok(State::Conflict(format!("Cannot replay {path}: {error}")))
                        }
                    };
                }
                parent = Some(id);
            }
            if tip == remote {
                self.update(&tip, Some(remote))?;
                return Ok(State::Synced);
            }
            if publish {
                // Persist the replay before pushing, so an interrupted or
                // ambiguously acknowledged push can be retried safely.
                self.update(&tip, Some(remote))?;
            }
        }
        if !publish {
            return Ok(State::Pending(
                "Local drawing commits have not been pushed.".into(),
            ));
        }
        match self.push(&tip, &branch) {
            Ok(()) => {
                self.update(&tip, Some(&tip))?;
                Ok(State::Synced)
            }
            Err(error) => Ok(State::Pending(error)),
        }
    }

    fn connected(&self) -> Result<()> {
        if self.resolve(LOCAL)?.is_none() {
            self.sync(false)?;
        }
        Ok(())
    }

    pub(super) fn list(&self) -> Result<Vec<String>> {
        let Some(local) = self.resolve(LOCAL)? else {
            return Ok(Vec::new());
        };
        let bytes = self.git(
            &["ls-tree", "-r", "-z", &local],
            None,
            "Cannot list drawings",
        )?;
        Ok(bytes
            .split(|byte| *byte == 0)
            .filter_map(|raw| {
                let (meta, path) = std::str::from_utf8(raw).ok()?.split_once('\t')?;
                (safe_path(path)
                    && (meta.starts_with("100644 ") || meta.starts_with("100755 "))
                    && path
                        .rsplit('/')
                        .next()
                        .is_some_and(ocs_save::is_drawing_name))
                .then(|| path.to_owned())
            })
            .collect())
    }

    pub(super) fn read(
        &self,
        path: &str,
        historical: Option<&str>,
        remote_only: bool,
    ) -> Result<Value> {
        let state = if historical.is_none() && !remote_only {
            Some(self.sync(false)?)
        } else {
            None
        };
        let local = if remote_only {
            self.fetch(&self.discover()?)?
                .ok_or("The remote branch has no revisions")?
        } else {
            self.connected()?;
            self.resolve(LOCAL)?
                .ok_or("The repository has no drawing revisions")?
        };
        let rev = if let Some(id) = historical {
            if !oid(id) {
                return Err("Unknown drawing revision".into());
            }
            if !self.ancestor(id, &local)? {
                let archives = self.text(
                    &[
                        "for-each-ref",
                        "--format=%(objectname)",
                        "refs/ocs/recovery/",
                    ],
                    None,
                    "Cannot read archived drawing history",
                )?;
                let mut archived = false;
                for tip in archives.lines() {
                    if self.ancestor(id, tip)? {
                        archived = true;
                        break;
                    }
                }
                if !archived {
                    return Err("Unknown drawing revision".into());
                }
            }
            id
        } else {
            &local
        };
        let entry = self
            .entry(Some(rev), path)?
            .filter(Entry::regular)
            .ok_or("Drawing file not found")?;
        let bytes = self.git(
            &["cat-file", "blob", &entry.id],
            None,
            "Cannot read drawing bytes",
        )?;
        let mut response = state.map_or_else(|| json!({}), State::json);
        response["data"] = json!(STANDARD.encode(bytes));
        response["version"] = json!(entry.id);
        Ok(response)
    }

    /// Explicit recovery. Archive the local history and adopt the current
    /// canonical branch in a single local ref transaction. Never pushes.
    pub(super) fn use_remote(&self) -> Result<State> {
        let remote = self
            .fetch(&self.discover()?)?
            .ok_or("The remote branch has no revisions")?;
        if let Some(local) = self.resolve(LOCAL)? {
            let commands = format!("update refs/ocs/recovery/{local} {local}\nupdate {LOCAL} {remote}\nupdate {BASE} {remote}\n");
            self.git(
                &["update-ref", "--stdin"],
                Some(commands.as_bytes()),
                "Cannot archive the local drawing history",
            )?;
        } else {
            self.update(&remote, Some(&remote))?;
        }
        Ok(State::Synced)
    }

    fn publish_copy(&self, path: &str, entry: &Entry, message: &[u8]) -> Result<bool> {
        let branch = self.branch()?;
        let Some(remote) = self.fetch(&branch)? else {
            return Ok(false);
        };
        let Some(base) = self.resolve(BASE)? else {
            return Ok(false);
        };
        if !self.ancestor(&base, &remote)? || self.entry(Some(&remote), path)?.is_some() {
            return Ok(false);
        }
        let tip = self.commit(Some(&remote), path, entry, message)?;
        self.push(&tip, &branch)?;
        Ok(true)
    }

    pub(super) fn history(&self, path: &str) -> Result<Value> {
        self.connected()?;
        let Some(local) = self.resolve(LOCAL)? else {
            return Ok(json!({"revisions":[]}));
        };
        let raw = self.git(
            &["log", "-z", "--format=%H%x00%s", &local, "--", path],
            None,
            "Cannot read drawing history",
        )?;
        let pairs: Vec<_> = raw
            .strip_suffix(&[0])
            .unwrap_or(&raw)
            .split(|byte| *byte == 0)
            .collect();
        let revisions: Vec<_> = pairs.chunks_exact(2).map(|pair|
            json!({"id":String::from_utf8_lossy(pair[0]),"message":String::from_utf8_lossy(pair[1])})).collect();
        Ok(json!({"revisions":revisions}))
    }

    pub(super) fn save(
        &self,
        path: &str,
        bytes: &[u8],
        expected: &str,
        message: &str,
    ) -> Result<Value> {
        self.connected()?;
        let local = self.resolve(LOCAL)?;
        let old = self.entry(local.as_deref(), path)?;
        if old.as_ref().is_some_and(|entry| !entry.regular()) {
            return Err("The drawing path is not a regular file".into());
        }
        if old.as_ref().map_or("", |entry| &entry.id) != expected {
            return Err(
                "The drawing changed in the Git workspace. Reload or save to a different path."
                    .into(),
            );
        }
        let id = self.text(
            &["hash-object", "-w", "--stdin"],
            Some(bytes),
            "Cannot store drawing bytes",
        )?;
        let entry = Entry {
            id: id.clone(),
            mode: old.map_or_else(|| "100644".into(), |entry| entry.mode),
        };
        if id != expected {
            let commit = self.commit(local.as_deref(), path, &entry, message.as_bytes())?;
            self.update(&commit, None)?;
        }
        let state = self.sync(true).unwrap_or_else(State::Pending);
        let mut response = if matches!(state, State::Conflict(_))
            && expected.is_empty()
            && self
                .publish_copy(path, &entry, message.as_bytes())
                .unwrap_or(false)
        {
            json!({"state":"synced","detail":"The copy was pushed. Other local drawings still conflict with the remote."})
        } else {
            state.json()
        };
        response["version"] = json!(id);
        Ok(response)
    }
}
