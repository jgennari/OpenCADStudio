//! Native Git drawing storage. The application's working directory and the
//! user's clones are never used as worktrees.
mod git;
mod repository;

use base64::{engine::general_purpose::STANDARD, Engine};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{fs, path::Path};

type Result<T> = std::result::Result<T, String>;

#[derive(Deserialize)]
struct Request {
    op: String,
    url: String,
    path: Option<String>,
    data: Option<String>,
    version: Option<String>,
    message: Option<String>,
    id: Option<String>,
    remote: Option<bool>,
    use_remote: Option<bool>,
}

/// Handle one native drawing Git request.
pub fn request(input: &str) -> String {
    fn execute(input: &str) -> Result<Value> {
        let root = ocs_base::config::config_dir()
            .ok_or("Cannot locate the OpenCADStudio configuration directory")?;
        dispatch(input, &root.join("git-workspaces-v1"))
    }
    encode(execute(input))
}

fn encode(result: Result<Value>) -> String {
    match result {
        Ok(mut value) => {
            value["ok"] = json!(true);
            value.to_string()
        }
        Err(error) => json!({"ok": false, "error": error}).to_string(),
    }
}

fn dispatch(input: &str, root: &Path) -> Result<Value> {
    let input: Request = serde_json::from_str(input).map_err(|_| "Invalid Git request JSON")?;
    validate_url(&input.url)?;
    let path = || {
        input
            .path
            .as_deref()
            .filter(|path| safe_path(path))
            .ok_or_else(|| "Invalid repository file path".to_owned())
    };
    match input.op.as_str() {
        "read" | "save" | "history" | "historical" => {
            path()?;
        }
        "list" | "sync" => {}
        _ => return Err("Unknown Git operation".into()),
    }
    private_dir(root)?;
    use std::fmt::Write as _;
    let mut key = String::with_capacity(64);
    for byte in Sha256::digest(input.url.as_bytes()) {
        write!(key, "{byte:02x}").expect("writing into a String cannot fail");
    }
    let workspace = root.join(key);
    private_dir(&workspace)?;
    let lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(workspace.join("operation.lock"))
        .map_err(|_| "Cannot open the Git workspace lock")?;
    lock.lock().map_err(|_| "Cannot lock the Git workspace")?;
    let repo = repository::Repository::open(&workspace, &input.url)?;
    match input.op.as_str() {
        "list" => {
            let state = repo.sync(false)?;
            let paths = repo.list()?;
            let mut value = state.json();
            value["paths"] = json!(paths);
            value["branch"] = json!(repo.branch()?);
            Ok(value)
        }
        "read" => repo.read(path()?, None, input.remote.unwrap_or(false)),
        "historical" => repo.read(
            path()?,
            Some(input.id.as_deref().ok_or("Missing revision ID")?),
            false,
        ),
        "history" => repo.history(path()?),
        "sync" if input.use_remote == Some(true) => Ok(repo.use_remote()?.json()),
        "sync" => Ok(repo.sync(true)?.json()),
        "save" => {
            let bytes = STANDARD
                .decode(input.data.as_deref().ok_or("Missing drawing data")?)
                .map_err(|_| "Invalid base64 drawing data")?;
            let version = input
                .version
                .as_deref()
                .ok_or("Missing expected drawing version")?;
            let message = input
                .message
                .as_deref()
                .filter(|message| !message.trim().is_empty())
                .unwrap_or("Save drawing");
            repo.save(path()?, &bytes, version, message)
        }
        _ => unreachable!(),
    }
}

fn private_dir(path: &Path) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(path)
        .map_err(|_| "Cannot create the private Git workspace")?;
    if !fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir()) {
        return Err("Invalid private Git workspace directory".into());
    }
    Ok(())
}

fn validate_url(url: &str) -> Result<()> {
    #[cfg(test)]
    if Path::new(url).is_absolute() {
        return Ok(());
    }
    let valid = !url.is_empty()
        && !url.starts_with('-')
        && !url
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '\\' | '?' | '#'))
        && if let Some((scheme, rest)) = url.split_once("://") {
            rest.split_once('/').is_some_and(|(authority, path)| {
                !authority.is_empty()
                    && !path.is_empty()
                    && match scheme {
                        "https" => {
                            !authority.contains('@')
                                && !authority.to_ascii_lowercase().contains("%40")
                        }
                        "ssh" => authority.split_once('@').is_none_or(|(user, host)| {
                            !user.is_empty()
                                && !user.contains([':', '%'])
                                && !host.is_empty()
                                && !host.contains('@')
                        }),
                        _ => false,
                    }
            })
        } else {
            url.split_once(':').is_some_and(|(host, path)| {
                !host.is_empty()
                    && !path.is_empty()
                    && !path.starts_with(':')
                    && !host.contains('/')
                    && !host.starts_with('@')
                    && host
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"@._-".contains(&c))
                    && host.matches('@').count() <= 1
            })
        };
    if valid {
        Ok(())
    } else {
        Err("Use an SSH or HTTPS clone URL without embedded credentials".into())
    }
}

fn safe_path(path: &str) -> bool {
    !path.is_empty()
        && !path
            .chars()
            .any(|c| c.is_control() || matches!(c, '\\' | ':'))
        && path.split('/').all(|part| {
            !part.is_empty() && !part.ends_with(['.', ' ']) && !part.eq_ignore_ascii_case(".git")
        })
}

fn oid(id: &str) -> bool {
    matches!(id.len(), 40 | 64) && id.bytes().all(|c| c.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests;
