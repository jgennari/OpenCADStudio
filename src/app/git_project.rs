//! Repository UI and drawing lifecycle. Git transports never receive implicit URLs.
use super::{Message, OpenCADStudio};
use crate::ui::messages::{GitMsg, TabMsg};
use base64::{engine::general_purpose::STANDARD, Engine};
use iced::widget::{button, column, container, row, scrollable, text, text_input};
use iced::{Element, Task};
use ocs_base::i18n::translate as tr;
use serde_json::{json, Value};
use std::path::Path;

#[derive(Clone, Debug)]
pub(super) struct Binding {
    url: String,
    path: String,
    version: String,
    stale: bool,
}

#[derive(Default)]
pub(super) struct Panel {
    shown: bool,
    url: String,
    username: String,
    token: String,
    connected: String,
    branch: String,
    paths: Vec<String>,
    path: String,
    note: String,
    status: String,
    history: Option<(u64, Vec<(String, String)>)>,
    pending: Option<Job>,
    restore_bytes: Option<Vec<u8>>,
    confirm_remote: Option<String>,
}

enum Job {
    List(String, Option<(Binding, u64, u64)>),
    Read(Binding, Option<(u64, u64)>),
    UseRemote(String, Option<(Binding, u64, u64)>),
    Sync(String),
    History(u64),
    Historical(Binding, u64, u64),
    Save(Binding, SaveSnapshot),
    Load(Binding, u64, LoadIntent),
    Restore(Binding, u64, u64, u64, Box<crate::loader::OpenedDrawing>),
}

struct SaveSnapshot {
    tab: u64,
    revision: u64,
    geometry: u64,
    camera: u64,
    attach: bool,
    close_after: bool,
}

#[derive(Clone, Copy)]
enum LoadIntent {
    New,
    Restore(u64, u64),
    Reopen(u64, u64),
}

fn extension(path: &str) -> Option<String> {
    let ext = Path::new(path).extension()?.to_str()?.to_ascii_lowercase();
    matches!(ext.as_str(), "dwg" | "dxf").then_some(ext)
}

fn clean_url(input: &str) -> Option<String> {
    let url = input.trim();
    if url.is_empty() || url.contains(['\n', '\r', '?', '#']) {
        return None;
    }
    if let Some((scheme, rest)) = url.split_once("://") {
        let authority = rest.split('/').next().unwrap_or_default();
        if (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
            && authority.contains('@')
            || authority
                .split('@')
                .next()
                .is_some_and(|u| authority.contains('@') && u.contains(':'))
        {
            return None;
        }
    }
    Some(url.to_owned())
}

#[cfg(not(target_arch = "wasm32"))]
async fn worker<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let (tx, rx) = iced::futures::channel::oneshot::channel();
    std::thread::Builder::new()
        .name("ocs-git-project".into())
        .spawn(move || {
            let _ = tx.send(work());
        })
        .map_err(|e| e.to_string())?;
    rx.await
        .map_err(|_| "Git drawing worker stopped".to_string())?
}

async fn request(input: Value) -> Result<Value, String> {
    let input = input.to_string();
    #[cfg(not(target_arch = "wasm32"))]
    let output = worker(move || Ok(crate::git_native::request(&input))).await?;
    #[cfg(target_arch = "wasm32")]
    let output = {
        use wasm_bindgen::{JsCast, JsValue};
        let call = || -> Result<js_sys::Promise, JsValue> {
            let global = js_sys::global();
            let f: js_sys::Function =
                js_sys::Reflect::get(&global, &"ocsGitRequest".into())?.dyn_into()?;
            f.call1(&global, &input.into())?.dyn_into()
        };
        let promise = call().map_err(|_| "Browser Git worker is unavailable".to_string())?;
        wasm_bindgen_futures::JsFuture::from(promise)
            .await
            .map_err(|e| {
                e.as_string()
                    .unwrap_or_else(|| "Browser Git request failed".into())
            })?
            .as_string()
            .ok_or_else(|| "Browser Git returned no response".to_string())?
    };
    let result: Value =
        serde_json::from_str(&output).map_err(|_| "Invalid Git response".to_string())?;
    if result["ok"] == true {
        Ok(result)
    } else {
        Err(result["error"]
            .as_str()
            .unwrap_or("Git request failed")
            .to_owned())
    }
}

fn blob(value: &Value) -> Result<(String, Vec<u8>), String> {
    let version = version(value)?;
    let bytes = STANDARD
        .decode(
            value["data"]
                .as_str()
                .ok_or("Git returned no drawing bytes")?,
        )
        .map_err(|_| "Git returned invalid drawing bytes")?;
    Ok((version, bytes))
}

fn version(value: &Value) -> Result<String, String> {
    value["version"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| "Git returned no drawing version".into())
}

async fn parse(
    path: String,
    bytes: Vec<u8>,
    state: std::sync::Arc<crate::io::OpenProgressState>,
) -> Result<Box<crate::loader::OpenedDrawing>, String> {
    let name = Path::new(&path)
        .file_name()
        .ok_or("Invalid drawing path")?
        .to_string_lossy()
        .into_owned();
    #[cfg(not(target_arch = "wasm32"))]
    {
        worker(move || {
            state.set(super::OPEN_PHASE_PARSING, 2000, 0, 1);
            // Do not resolve repository-relative resources against the host filesystem.
            let mut doc = crate::io::load_bytes(&name, bytes)?;
            crate::io::normalize_block_origins(&mut doc);
            crate::entities::center_native::import(&mut doc);
            crate::io::linetypes::repair_document(&mut doc);
            doc.source_path = Some(path.clone());
            crate::entities::field::update_fields(&mut doc, 1, None);
            let caches = crate::scene::build_derived_caches_impl(&doc, None, None);
            Ok(Box::new((name, path.into(), doc, caches, None)))
        })
        .await
    }
    #[cfg(target_arch = "wasm32")]
    {
        let mut opened = crate::loader::open_repository_bytes(name, bytes.into(), state).await?;
        opened.1 = path.clone().into();
        opened.2.source_path = Some(path);
        Ok(Box::new(opened))
    }
}

impl OpenCADStudio {
    fn git_input(&self, op: &str, url: &str) -> Value {
        let mut input = json!({"op":op,"url":url});
        if cfg!(target_arch = "wasm32") && self.git_project.url.trim() == url {
            input["username"] = json!(self.git_project.username);
            input["token"] = json!(self.git_project.token);
        }
        input
    }

    fn git_error(&mut self, error: impl Into<String>) -> Task<Message> {
        let mut error = error.into();
        if !self.git_project.token.is_empty() {
            error = error.replace(&self.git_project.token, "[redacted]");
        }
        self.command_line.push_error(&error);
        self.git_project.status = error;
        Task::none()
    }

    fn git_start(&mut self, job: Job, input: Value) -> Task<Message> {
        self.git_project.pending = Some(job);
        self.git_project.status = tr("Working…").into_owned();
        Task::perform(request(input), |reply| Message::Git(GitMsg::Reply(reply)))
    }

    fn git_record_state(&mut self, url: &str, reply: &Value) {
        let state = match reply["state"].as_str() {
            Some(s @ ("synced" | "pending" | "conflict")) => s,
            _ => return,
        };
        self.prefs
            .git_sync_states
            .insert(url.to_owned(), state.to_owned());
        self.persist_settings_if_changed();
        self.git_project.status = match state {
            "pending" => tr("Committed locally. Sync pending."),
            "conflict" => tr("Conflict. Local work kept. Retry sync or save under a new path."),
            _ => tr("Synced."),
        }
        .into_owned();
        if let Some(detail) = reply["detail"].as_str() {
            let detail = if self.git_project.token.is_empty() {
                detail.to_owned()
            } else {
                detail.replace(&self.git_project.token, "[redacted]")
            };
            self.git_project.status.push(' ');
            self.git_project.status.push_str(&detail);
        }
    }

    fn git_tab(&self, id: u64) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }

    pub(super) fn git_normal_save(&mut self, i: usize, close_after: bool) -> Option<Task<Message>> {
        let binding = self.tabs[i].git_binding.clone()?;
        Some(self.git_save(i, binding, false, close_after))
    }

    pub(super) fn git_save_in_flight(&self, i: usize) -> bool {
        matches!(&self.git_project.pending, Some(Job::Save(_, snapshot)) if snapshot.tab == self.tabs[i].id)
    }

    fn git_save(
        &mut self,
        i: usize,
        binding: Binding,
        attach: bool,
        close_after: bool,
    ) -> Task<Message> {
        let failure = |app: &mut Self, message| {
            let error = app.git_error(message);
            if close_after {
                Task::batch([error, app.open_unsaved_dialog_window()])
            } else {
                error
            }
        };
        #[cfg(not(target_arch = "wasm32"))]
        if self
            .file_jobs
            .active_save_jobs
            .contains_key(&self.tabs[i].id)
            && !self.autosave_is_running(self.tabs[i].id)
        {
            return failure(
                self,
                tr("A local save is already running for this drawing."),
            );
        }
        #[cfg(target_arch = "wasm32")]
        if crate::io::fs_access::web_save_in_flight() == Some(self.tabs[i].id) {
            return failure(
                self,
                tr("A local save is already running for this drawing."),
            );
        }
        if binding.stale && !attach {
            return failure(
                self,
                tr("Reopen the Git drawing before saving, or save a copy to a new path."),
            );
        }
        let Some(ext) = extension(&binding.path) else {
            return failure(self, tr("Choose a .dwg or .dxf path."));
        };
        if self.lifecycle.read_only || self.tabs[i].is_start || self.refuse_block_test_save(i) {
            return failure(self, tr("This drawing cannot be saved to Git."));
        }
        if self.git_project.pending.is_some() {
            return failure(self, tr("A Git operation is already running."));
        }
        if !attach && self.tabs[i].recovery_save_as_required {
            return failure(
                self,
                tr("Save the recovered drawing to a new repository path."),
            );
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.prepare_native_save(i);
        #[cfg(target_arch = "wasm32")]
        {
            self.tabs[i].scene.update_fields(2, None);
            self.sync_view_state_for_save(i);
            self.stamp_header_sysvars(i);
            self.sync_solid_models_for_save(i);
            self.tabs[i].scene.sync_native_parametric_graph();
        }
        let tab = &self.tabs[i];
        let doc = tab.document_for_save();
        if let Some(session) = tab.ifccad_session.as_ref() {
            if let Err(e) = session.check_destination(&doc, &ext) {
                return failure(self, e.into());
            }
        }
        let mut input = self.git_input("save", &binding.url);
        input["path"] = json!(binding.path);
        input["version"] = json!(binding.version);
        let note = self.git_project.note.trim();
        if !note.is_empty() {
            input["message"] = json!(note);
        }
        self.git_project.pending = Some(Job::Save(
            binding,
            SaveSnapshot {
                tab: tab.id,
                revision: tab.edit_revision,
                geometry: tab.scene.epochs.geometry_epoch,
                camera: tab.scene.epochs.camera_generation,
                attach,
                close_after,
            },
        ));
        self.git_project.status = tr("Saving drawing…").into_owned();
        Task::perform(
            async move {
                let bytes = serialize(doc, ext).await?;
                input["data"] = json!(STANDARD.encode(bytes));
                request(input).await
            },
            |reply| Message::Git(GitMsg::Reply(reply)),
        )
    }

    pub(super) fn update_git(&mut self, msg: GitMsg) -> Task<Message> {
        let panel = &mut self.git_project;
        match msg {
            GitMsg::Toggle => panel.shown = !panel.shown,
            GitMsg::Url(url) if panel.pending.is_none() => {
                panel.url = url;
                panel.token.clear();
                panel.username.clear();
            }
            GitMsg::Username(s) if panel.pending.is_none() => panel.username = s,
            GitMsg::Token(s) if panel.pending.is_none() => panel.token = s,
            GitMsg::Path(s) if panel.pending.is_none() => panel.path = s,
            GitMsg::Note(s) if panel.pending.is_none() => panel.note = s,
            GitMsg::Reply(reply) => return self.git_reply(reply),
            GitMsg::Loaded(reply) => return self.git_loaded(reply),
            _ if panel.pending.is_some() => {}
            GitMsg::Recent(url) => {
                if panel.url != url {
                    panel.token.clear();
                    panel.username.clear();
                }
                panel.url = url;
                return self.update_git(GitMsg::Connect);
            }
            GitMsg::Connect => {
                let Some(url) = clean_url(&panel.url) else {
                    return self.git_error(tr("Enter a clone URL without embedded credentials."));
                };
                panel.connected.clear();
                panel.paths.clear();
                let input = self.git_input("list", &url);
                return self.git_start(Job::List(url, None), input);
            }
            GitMsg::Open(path) if !panel.connected.is_empty() && panel.paths.contains(&path) => {
                let url = panel.connected.clone();
                if let Some(i) = self.tabs.iter().position(|tab| {
                    tab.git_binding
                        .as_ref()
                        .is_some_and(|b| b.url == url && b.path == path)
                }) {
                    let tab = &self.tabs[i];
                    let b = tab.git_binding.clone().unwrap();
                    if b.stale {
                        if tab.dirty || tab.active_block_edit.is_some() {
                            return self
                                .git_error(tr("Save a copy before reopening this drawing."));
                        }
                        return self.git_read(b, Some((tab.id, tab.edit_revision)));
                    }
                    return self.update_inner(Message::Tab(TabMsg::Switch(i)));
                }
                return self.git_read(
                    Binding {
                        url,
                        path,
                        version: String::new(),
                        stale: false,
                    },
                    None,
                );
            }
            GitMsg::SaveNew if !panel.connected.is_empty() => {
                let binding = Binding {
                    url: panel.connected.clone(),
                    path: panel.path.trim().into(),
                    version: String::new(),
                    stale: false,
                };
                if self.tabs.iter().any(|tab| {
                    tab.git_binding
                        .as_ref()
                        .is_some_and(|b| b.url == binding.url && b.path == binding.path)
                }) {
                    return self
                        .git_error("This repository path is already open. Use Save to update it.");
                }
                return self.git_save(self.active_tab, binding, true, false);
            }
            GitMsg::Retry | GitMsg::RetryConnected => {
                let url = if matches!(msg, GitMsg::RetryConnected) {
                    self.git_project.connected.clone()
                } else {
                    self.git_active_url().to_owned()
                };
                if !url.is_empty() {
                    let input = self.git_input("sync", &url);
                    return self.git_start(Job::Sync(url), input);
                }
            }
            GitMsg::AskUseRemote => {
                let url = self.git_active_url().to_owned();
                if self
                    .prefs
                    .git_sync_states
                    .get(&url)
                    .is_some_and(|s| s == "conflict")
                {
                    self.git_project.confirm_remote = Some(url);
                }
            }
            GitMsg::CancelUseRemote => self.git_project.confirm_remote = None,
            GitMsg::UseRemote => {
                let Some(url) = self.git_project.confirm_remote.take() else {
                    return Task::none();
                };
                if self.lifecycle.read_only || url != self.git_active_url() {
                    return self.git_error(tr("The selected repository changed. Try again."));
                }
                if self.file_jobs.opening.is_some() {
                    return self.git_error(tr(
                        "Another drawing is opening. Try again when it finishes.",
                    ));
                }
                let mut bound = self.tabs.iter().filter_map(|tab| {
                    tab.git_binding
                        .as_ref()
                        .filter(|b| b.url == url)
                        .map(|b| (tab, b))
                });
                let first = bound.next();
                if bound.next().is_some()
                    || first.is_some_and(|(tab, _)| tab.id != self.tabs[self.active_tab].id)
                {
                    return self.git_error(tr(
                        "Close other drawings from this repository before using the remote branch.",
                    ));
                }
                if first.is_some_and(|(tab, _)| tab.dirty || tab.active_block_edit.is_some()) {
                    return self.git_error(tr(
                        "Save a copy of your changes before using the remote branch.",
                    ));
                }
                let reopen = first.map(|(tab, b)| (b.clone(), tab.id, tab.edit_revision));
                let mut input = self.git_input("sync", &url);
                input["use_remote"] = json!(true);
                return self.git_start(Job::UseRemote(url, reopen), input);
            }
            GitMsg::History => {
                let tab = &self.tabs[self.active_tab];
                if let Some(b) = tab.git_binding.as_ref() {
                    let mut input = self.git_input("history", &b.url);
                    input["path"] = json!(b.path);
                    self.git_project.history = None;
                    return self.git_start(Job::History(tab.id), input);
                }
            }
            GitMsg::Restore(id) => {
                let tab = &self.tabs[self.active_tab];
                if self.lifecycle.read_only || tab.dirty || tab.active_block_edit.is_some() {
                    return self.git_error(tr(
                        "Finish editing and save the drawing before restoring a revision.",
                    ));
                }
                if let Some(b) = tab.git_binding.clone().filter(|b| !b.stale) {
                    if !panel.history.as_ref().is_some_and(|(owner, rows)| {
                        *owner == tab.id && rows.iter().any(|(oid, _)| oid == &id)
                    }) {
                        return Task::none();
                    }
                    let mut input = self.git_input("historical", &b.url);
                    input["path"] = json!(b.path);
                    input["id"] = json!(id);
                    return self.git_start(Job::Historical(b, tab.id, tab.edit_revision), input);
                }
            }
            _ => {}
        }
        Task::none()
    }

    fn git_reply(&mut self, reply: Result<Value, String>) -> Task<Message> {
        let Some(job) = self.git_project.pending.take() else {
            return Task::none();
        };
        let reply = match reply {
            Ok(reply) => reply,
            Err(error) => {
                if let Job::Restore(_, _, _, open, _) = &job {
                    self.git_end_open(*open);
                }
                let failure = self.git_error(error);
                if matches!(
                    job,
                    Job::Save(
                        _,
                        SaveSnapshot {
                            close_after: true,
                            ..
                        }
                    )
                ) {
                    return Task::batch([failure, self.open_unsaved_dialog_window()]);
                }
                return failure;
            }
        };
        self.git_project.status.clear();
        match job {
            Job::List(url, reopen) => {
                self.git_project.paths = reply["paths"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .filter(|p| extension(p).is_some())
                    .map(str::to_owned)
                    .collect();
                self.git_project.connected = url.clone();
                self.git_project.branch = reply["branch"].as_str().unwrap_or_default().into();
                self.prefs.git_recent_urls.retain(|old| old != &url);
                self.prefs.git_recent_urls.insert(0, url.clone());
                self.prefs.git_recent_urls.truncate(12);
                self.prefs.git_sync_states.retain(|url, state| {
                    state != "synced" || self.prefs.git_recent_urls.contains(url)
                });
                self.persist_settings_if_changed();
                self.git_record_state(&url, &reply);
                if let Some((b, id, rev)) = reopen {
                    if !self.git_project.paths.contains(&b.path) {
                        return self.git_error(tr("The drawing is absent on the remote branch. The editor buffer was kept."));
                    }
                    return self.git_read(b, Some((id, rev)));
                }
            }
            Job::UseRemote(url, reopen) => {
                self.git_record_state(&url, &reply);
                if reply["state"] == "synced" {
                    for tab in &mut self.tabs {
                        if let Some(b) = tab.git_binding.as_mut().filter(|b| b.url == url) {
                            b.stale = true;
                        }
                    }
                    self.git_project.history = None;
                    let input = self.git_input("list", &url);
                    return self.git_start(Job::List(url, reopen), input);
                }
            }
            Job::Read(mut b, reopen) => {
                self.git_record_state(&b.url, &reply);
                let (version, bytes) = match blob(&reply) {
                    Ok(v) => v,
                    Err(e) => return self.git_error(e),
                };
                b.version = version;
                b.stale = false;
                return self.git_parse(
                    b,
                    bytes,
                    reopen.map_or(LoadIntent::New, |(id, rev)| LoadIntent::Reopen(id, rev)),
                );
            }
            Job::Sync(url) => self.git_record_state(&url, &reply),
            Job::History(id) => {
                let rows = reply["revisions"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|r| {
                        Some((
                            r["id"].as_str()?.to_owned(),
                            r["message"].as_str()?.to_owned(),
                        ))
                    })
                    .collect();
                self.git_project.history = Some((id, rows));
            }
            Job::Historical(b, id, rev) => {
                let (_, bytes) = match blob(&reply) {
                    Ok(v) => v,
                    Err(e) => return self.git_error(e),
                };
                return self.git_parse(b, bytes, LoadIntent::Restore(id, rev));
            }
            Job::Save(mut b, snapshot) => {
                let saved = match version(&reply) {
                    Ok(v) => v,
                    Err(e) => return self.git_error(e),
                };
                b.version = saved;
                // A new path can be pushed by itself while the original
                // path still conflicts. The save response describes that
                // copy, not necessarily the state of the whole workspace.
                let verify_workspace =
                    snapshot.attach && reply["state"] == "synced" && reply["detail"].is_string();
                let url = b.url.clone();
                if !verify_workspace {
                    self.git_record_state(&url, &reply);
                }
                if self.git_project.connected == b.url && !self.git_project.paths.contains(&b.path)
                {
                    self.git_project.paths.push(b.path.clone());
                    self.git_project.paths.sort();
                }
                self.git_project.history = None;
                self.git_project.note.clear();
                if let Some(i) = self.git_tab(snapshot.tab) {
                    if snapshot.attach {
                        self.tabs[i].tab_title = Path::new(&b.path)
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned();
                        self.tabs[i].current_path = None;
                        self.tabs[i].scene.models.material_base_dir = None;
                        self.tabs[i].scene.session.document.source_path = Some(b.path.clone());
                        #[cfg(not(target_arch = "wasm32"))]
                        {
                            self.tabs[i].edit_lease = None;
                            self.tabs[i].edit_lock_conflict = false;
                            self.tabs[i].disk_fingerprint = None;
                        }
                        #[cfg(target_arch = "wasm32")]
                        crate::io::fs_access::drop_handle(self.tabs[i].id);
                        self.tabs[i].recovery_save_as_required = false;
                        #[cfg(target_arch = "wasm32")]
                        self.persist_web_session();
                    }
                    self.tabs[i].git_binding = Some(b);
                    let tab = &mut self.tabs[i];
                    if tab.edit_revision == snapshot.revision
                        && tab.scene.epochs.geometry_epoch == snapshot.geometry
                        && tab.scene.epochs.camera_generation == snapshot.camera
                    {
                        tab.dirty = false;
                        tab.scene.note_tables_saved();
                    }
                    self.command_line
                        .push_output(tr("Drawing committed to Git.").as_ref());
                    if snapshot.close_after {
                        return self.git_finish_close(i);
                    }
                }
                if verify_workspace {
                    let input = self.git_input("list", &url);
                    return self.git_start(Job::List(url, None), input);
                }
            }
            Job::Restore(mut b, id, rev, open, doc) => {
                let saved = match version(&reply) {
                    Ok(v) => v,
                    Err(e) => {
                        self.git_end_open(open);
                        return self.git_error(e);
                    }
                };
                b.version = saved;
                self.git_record_state(&b.url, &reply);
                self.git_project.history = None;
                if let Some(i) = self.git_tab(id) {
                    if self.git_can_replace(i, rev, &b) && self.git_owns_open(open) {
                        return self.install_opened_drawing(*doc, Some(b), Some(i));
                    }
                    if self.git_same_binding(i, &b) {
                        self.tabs[i].git_binding = Some(b);
                        self.tabs[i].dirty = true;
                    }
                }
                self.git_end_open(open);
                return self.git_error(tr("Revision committed. The editor buffer was kept because the open was cancelled or the drawing changed."));
            }
            Job::Load(..) => {}
        }
        Task::none()
    }

    fn git_parse(&mut self, b: Binding, bytes: Vec<u8>, intent: LoadIntent) -> Task<Message> {
        if self.file_jobs.opening.is_some() {
            return self.git_error(tr(
                "Another drawing is opening. Try again when it finishes.",
            ));
        }
        let open = self.next_open_id();
        let state =
            std::sync::Arc::new(crate::io::OpenProgressState::new(super::OPEN_PHASE_READING));
        self.file_jobs.opening = Some(super::OpenProgress {
            id: open,
            name: b.path.clone(),
            size_bytes: bytes.len() as u64,
            source_path: None,
            state: state.clone(),
            started: iced::time::Instant::now(),
            recovery_error: None,
            recovery_read_stats: None,
            #[cfg(not(target_arch = "wasm32"))]
            fingerprint: None,
            #[cfg(target_arch = "wasm32")]
            recovery_bytes: None,
        });
        let path = b.path.clone();
        self.git_project.pending = Some(Job::Load(b, open, intent));
        // Keep the original bytes for an exact restore, without a reserialization.
        self.git_project.restore_bytes =
            matches!(intent, LoadIntent::Restore(..)).then(|| bytes.clone());
        Task::perform(parse(path, bytes, state), |reply| {
            Message::Git(GitMsg::Loaded(reply))
        })
    }

    fn git_loaded(
        &mut self,
        reply: Result<Box<crate::loader::OpenedDrawing>, String>,
    ) -> Task<Message> {
        let Some(Job::Load(b, open, intent)) = self.git_project.pending.take() else {
            return Task::none();
        };
        let bytes = self.git_project.restore_bytes.take();
        if !self.git_owns_open(open) {
            return Task::none();
        }
        let doc = match reply {
            Ok(doc) => doc,
            Err(e) => {
                self.git_end_open(open);
                return self.git_error(e);
            }
        };
        match intent {
            LoadIntent::Reopen(id, rev) => {
                if let Some(i) = self
                    .git_tab(id)
                    .filter(|&i| self.git_can_replace(i, rev, &b))
                {
                    self.install_opened_drawing(*doc, Some(b), Some(i))
                } else {
                    self.git_end_open(open);
                    self.git_error(tr(
                        "The drawing changed while reopening. The editor buffer was kept.",
                    ))
                }
            }
            LoadIntent::Restore(id, rev) => {
                if !self
                    .git_tab(id)
                    .is_some_and(|i| self.git_can_replace(i, rev, &b))
                {
                    self.git_end_open(open);
                    return self.git_error(tr(
                        "The drawing changed before restoration. No revision was committed.",
                    ));
                }
                let mut input = self.git_input("save", &b.url);
                input["path"] = json!(b.path);
                input["version"] = json!(b.version);
                input["message"] = json!("Restore drawing revision");
                input["data"] = json!(STANDARD.encode(bytes.expect("historical bytes")));
                self.git_start(Job::Restore(b, id, rev, open, doc), input)
            }
            LoadIntent::New => self.install_opened_drawing(*doc, Some(b), None),
        }
    }

    fn git_active_url(&self) -> &str {
        self.tabs[self.active_tab]
            .git_binding
            .as_ref()
            .map_or(&self.git_project.connected, |b| &b.url)
    }

    fn git_read(&mut self, b: Binding, reopen: Option<(u64, u64)>) -> Task<Message> {
        let mut input = self.git_input("read", &b.url);
        input["path"] = json!(b.path);
        self.git_start(Job::Read(b, reopen), input)
    }

    fn git_same_binding(&self, i: usize, binding: &Binding) -> bool {
        self.tabs[i]
            .git_binding
            .as_ref()
            .is_some_and(|b| b.url == binding.url && b.path == binding.path)
    }

    fn git_can_replace(&self, i: usize, rev: u64, binding: &Binding) -> bool {
        self.git_same_binding(i, binding)
            && !self.tabs[i].dirty
            && self.tabs[i].edit_revision == rev
            && self.tabs[i].active_block_edit.is_none()
    }

    fn git_finish_close(&mut self, i: usize) -> Task<Message> {
        match self.pending.pending_close.clone() {
            Some(super::PendingClose::Tab(id)) if id == self.tabs[i].id => {
                if self.tabs[i].dirty {
                    return self.open_unsaved_dialog_window();
                }
                self.pending.pending_close = None;
                let close = self.update_inner(Message::Tab(TabMsg::Close(id)));
                Task::batch([close, self.continue_tab_close_queue()])
            }
            Some(super::PendingClose::Quit) => {
                if self.tabs.iter().any(|tab| tab.dirty) {
                    self.open_unsaved_dialog_window()
                } else {
                    self.pending.pending_close = None;
                    self.exit_app()
                }
            }
            _ => Task::none(),
        }
    }

    fn git_owns_open(&self, open: u64) -> bool {
        self.file_jobs
            .opening
            .as_ref()
            .is_some_and(|p| p.id == open)
    }

    fn git_end_open(&mut self, open: u64) {
        if self.git_owns_open(open) {
            self.file_jobs.opening.take();
        }
    }

    pub(super) fn git_chrome_action(&self) -> Element<'_, Message> {
        let binding = self.tabs[self.active_tab].git_binding.as_ref();
        let state = self
            .prefs
            .git_sync_states
            .get(self.git_active_url())
            .map(String::as_str);
        let label = match (binding, state) {
            (Some(b), _) if b.stale => tr("Git project · Reopen required"),
            (_, Some("pending")) => tr("Git project · Sync pending"),
            (_, Some("conflict")) => tr("Git project · Conflict"),
            (Some(_), Some("synced")) => tr("Git project · Synced"),
            (Some(_), _) => tr("Git project · Sync unknown"),
            _ => tr("Git project"),
        };
        button(text(label).size(12))
            .on_press(Message::Git(GitMsg::Toggle))
            .height(crate::ui::style::kit_metrics::TAB_H)
            .padding([0, 8])
            .into()
    }

    pub(super) fn git_chrome_panel(&self) -> Option<Element<'_, Message>> {
        let p = &self.git_project;
        if !p.shown {
            return None;
        }
        let tab = &self.tabs[self.active_tab];
        let binding = tab.git_binding.as_ref();
        let action = |label, msg| {
            button(text(label)).on_press_maybe(p.pending.is_none().then_some(Message::Git(msg)))
        };
        let mut bar = row![].spacing(6).align_y(iced::Center);
        if !self.git_active_url().is_empty() {
            bar = bar.push(action(tr("Retry sync"), GitMsg::Retry));
        }
        if !self.lifecycle.read_only
            && self
                .prefs
                .git_sync_states
                .get(self.git_active_url())
                .is_some_and(|s| s == "conflict")
        {
            bar = bar.push(action(tr("Use remote branch…"), GitMsg::AskUseRemote));
        }
        if !p.status.is_empty() {
            bar = bar.push(text(p.status.as_str()).size(13));
        }
        let busy = p.pending.is_some();
        let mut contents = column![
            bar,
            row![
                text_input(tr("Repository clone URL").as_ref(), &p.url)
                    .on_input(|s| Message::Git(GitMsg::Url(s))),
                action(tr("Open repository"), GitMsg::Connect),
            ]
            .spacing(6)
        ]
        .spacing(5);
        if cfg!(target_arch = "wasm32") {
            contents = contents.push(
                row![
                    text_input(tr("Username (optional)").as_ref(), &p.username)
                        .on_input(|s| Message::Git(GitMsg::Username(s))),
                    text_input(tr("Token (optional, session only)").as_ref(), &p.token)
                        .secure(true)
                        .on_input(|s| Message::Git(GitMsg::Token(s))),
                ]
                .spacing(6),
            );
        }
        let mut list = column![].spacing(3);
        if let Some((id, revisions)) = &p.history {
            if *id == tab.id {
                list = list.push(text(tr("Revision history · Restore adds a new commit")));
                if revisions.is_empty() {
                    list = list.push(text(tr("No revisions.")));
                }
                for (id, subject) in revisions {
                    list = list.push(
                        row![
                            button(text(tr("Restore as new commit"))).on_press_maybe(
                                (!busy && !tab.dirty && !self.lifecycle.read_only)
                                    .then(|| Message::Git(GitMsg::Restore(id.clone())))
                            ),
                            text(format!(
                                "{}  {}",
                                id.chars().take(8).collect::<String>(),
                                subject.lines().next().unwrap_or_default()
                            )),
                        ]
                        .spacing(6),
                    );
                }
            }
        }

        for url in &self.prefs.git_recent_urls {
            list = list.push(
                button(text(url))
                    .on_press_maybe((!busy).then(|| Message::Git(GitMsg::Recent(url.clone())))),
            );
        }
        if !p.connected.is_empty() {
            contents = contents.push(
                row![
                    text(format!("{} · {}", p.connected, p.branch)),
                    action(tr("Retry listed repository"), GitMsg::RetryConnected)
                ]
                .spacing(6),
            );
            for path in &p.paths {
                list = list.push(
                    button(text(path))
                        .on_press_maybe((!busy).then(|| Message::Git(GitMsg::Open(path.clone())))),
                );
            }
            if p.paths.is_empty() {
                list = list.push(text(tr("No drawings in this repository.")));
            }
            if !tab.is_start && !self.lifecycle.read_only {
                contents = contents.push(
                    row![
                        text_input(tr("New path, e.g. plans/site.dwg").as_ref(), &p.path)
                            .on_input(|s| Message::Git(GitMsg::Path(s))),
                        action(
                            if binding.is_some() {
                                tr("Save copy to repository")
                            } else {
                                tr("Save to repository")
                            },
                            GitMsg::SaveNew
                        ),
                    ]
                    .spacing(6),
                );
            }
        }
        if let Some(url) = p
            .confirm_remote
            .as_ref()
            .filter(|url| url.as_str() == self.git_active_url())
        {
            contents = contents.push(text(url));
            contents = contents.push(text(tr("Use the remote branch and reopen the drawing? Local commits are archived. Save a copy first to keep working from your local version.")));
            contents = contents.push(
                row![
                    action(tr("Use remote and reopen"), GitMsg::UseRemote),
                    action(tr("Cancel"), GitMsg::CancelUseRemote)
                ]
                .spacing(6),
            );
        }
        if let Some(b) = binding {
            contents = contents.push(
                row![
                    text(b.path.as_str()),
                    action(tr("History"), GitMsg::History)
                ]
                .spacing(6),
            );
        }
        if (binding.is_some() || !p.connected.is_empty())
            && !tab.is_start
            && !self.lifecycle.read_only
        {
            contents = contents.push(
                text_input(tr("Commit message (optional)").as_ref(), &p.note)
                    .on_input(|s| Message::Git(GitMsg::Note(s))),
            );
        }
        contents = contents.push(scrollable(list).height(iced::Length::Fixed(135.0)));
        Some(container(contents).padding([4, 6]).into())
    }
}

async fn serialize(doc: document::Document, ext: String) -> Result<Vec<u8>, String> {
    let write_prepare = move || -> Result<(document::Document, String), String> {
        let version = doc.version;
        let prepared = crate::io::prepare_document_for_save(doc, version);
        let loses_data = if ext == "dxf" {
            ocs_save::has_omitted_dxf_records(&prepared)
        } else {
            prepared
                .entities()
                .any(|e| ocs_save::dwg_skips_entity(e, prepared.version))
                || prepared
                    .objects
                    .values()
                    .any(|o| ocs_save::dwg_skips_object(o, prepared.version))
        };
        if loses_data {
            return Err(
                "Repository save would omit drawing records. Use Save As to review the conversion."
                    .into(),
            );
        }
        Ok((prepared, ext))
    };
    #[cfg(not(target_arch = "wasm32"))]
    return worker(move || {
        let (prepared, ext) = write_prepare()?;
        ocs_save::serialize_document(&prepared, &ext)
    })
    .await;
    #[cfg(target_arch = "wasm32")]
    {
        let (prepared, ext) = write_prepare()?;
        crate::io::serialize_prepared_document(&prepared, &ext, false, None).await
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use iced::futures::{executor::block_on, StreamExt};

    fn click(app: &mut OpenCADStudio, label: &str) {
        let messages = {
            let mut ui = iced_test::Simulator::with_size(
                iced::Settings::default(),
                (1600.0, 900.0),
                app.view_main(),
            );
            ui.click(label).unwrap_or_else(|e| panic!("{label}: {e:?}"));
            ui.into_messages().collect::<Vec<_>>()
        };
        for message in messages {
            let _ = app.update(message);
        }
    }

    fn finish_load(app: &mut OpenCADStudio, value: Value) {
        let task = app.update(Message::Git(GitMsg::Reply(Ok(value))));
        let mut stream = iced_runtime::task::into_stream(task).expect("drawing parser task");
        while let Some(action) = block_on(stream.next()) {
            if let iced_runtime::Action::Output(message @ Message::Git(GitMsg::Loaded(_))) = action
            {
                let _ = app.update(message);
                return;
            }
        }
        panic!("drawing parser produced no completion");
    }

    #[test]
    fn git_project_native_chrome_smoke() {
        let _lock = crate::headless_ui_lock();
        std::thread::Builder::new()
            .stack_size(32 * 1024 * 1024)
            .spawn(|| {
                const URL: &str = "https://git.invalid/drawings.git";
                let send = |app: &mut OpenCADStudio, msg| {
                    let _ = app.update(Message::Git(msg));
                };
                let reply = |app: &mut OpenCADStudio, value| {
                    send(app, GitMsg::Reply(Ok(value)));
                };
                let mut app = OpenCADStudio::new_for_test();
                app.win_size = (1600.0, 900.0).into();
                app.active_modal = None;
                app.pending.pending_startup_modals.clear();
                click(&mut app, "Git project");
                assert!(app.git_project.shown);
                send(&mut app, GitMsg::Url(URL.into()));
                click(&mut app, "Open repository");
                assert!(matches!(&app.git_project.pending, Some(Job::List(url, None)) if url == URL));
                reply(&mut app, json!({"paths":["plan.dxf"],"branch":"main","state":"pending"}));
                assert_eq!(app.prefs.git_recent_urls, [URL]);

                let _ = app.update(Message::Tab(TabMsg::New));
                let new_tab = app.active_tab;
                let new_id = app.tabs[new_tab].id;
                send(&mut app, GitMsg::Path("first.dxf".into()));
                click(&mut app, "Save to repository");
                assert!(matches!(&app.git_project.pending, Some(Job::Save(b, snapshot))
                    if b.version.is_empty() && snapshot.attach));
                reply(&mut app, json!({"version":"created","state":"pending"}));
                assert_eq!(app.tabs[new_tab].tab_display_name(), "first.dxf");
                let _ = app.update(Message::Tab(TabMsg::Close(new_id)));

                click(&mut app, "plan.dxf");
                let doc = document::Document::new();
                let data = STANDARD.encode(crate::io::save_to_bytes(&doc, "dxf", doc.version).unwrap());
                finish_load(&mut app, json!({"version":"original","data":data,"state":"pending"}));
                let i = app.active_tab;
                assert_eq!(app.tabs[i].tab_display_name(), "plan.dxf");
                assert!(app.tabs[i].current_path.is_none());

                click(&mut app, "Git project · Sync pending");
                assert!(!app.git_project.shown);
                app.tabs[i].dirty = true;
                let _ = app.on_save_file();
                assert!(matches!(&app.git_project.pending, Some(Job::Save(b, _)) if b.version == "original"));
                send(&mut app, GitMsg::Reply(Err("Rejected".into())));
                assert!(app.tabs[i].dirty);
                let _ = app.on_save_file();
                reply(&mut app, json!({"version":"saved","state":"conflict"}));
                assert!(!app.tabs[i].dirty);
                click(&mut app, "Git project · Conflict");
                assert!(app.git_project.shown);

                click(&mut app, "History");
                reply(&mut app, json!({"revisions":[{"id":"original","message":"First commit"}]}));
                click(&mut app, "Restore as new commit");
                finish_load(&mut app, json!({"version":"original","data":data}));
                assert!(matches!(&app.git_project.pending, Some(Job::Restore(b, ..)) if b.version == "saved"));
                reply(&mut app, json!({"version":"restored","state":"conflict"}));
                assert_eq!(app.tabs[i].git_binding.as_ref().unwrap().version, "restored");

                click(&mut app, "Use remote branch…");
                app.tabs[i].dirty = true;
                click(&mut app, "Use remote and reopen");
                assert!(app.git_project.pending.is_none());
                assert!(app.tabs[i].dirty);

                send(&mut app, GitMsg::Path("copy.dxf".into()));
                click(&mut app, "Save copy to repository");
                reply(&mut app, json!({"version":"copied","state":"synced","detail":"Copy pushed"}));
                assert_eq!(app.prefs.git_sync_states[URL], "conflict");
                assert!(matches!(&app.git_project.pending, Some(Job::List(_, None))));
                reply(&mut app, json!({"paths":["plan.dxf","copy.dxf"],"branch":"main","state":"conflict"}));
                click(&mut app, "Use remote branch…");
                click(&mut app, "Use remote and reopen");
                assert!(matches!(&app.git_project.pending, Some(Job::UseRemote(_, Some(_)))));
                reply(&mut app, json!({"state":"synced"}));
                assert!(app.tabs[i].git_binding.as_ref().unwrap().stale);
                reply(&mut app, json!({"paths":["plan.dxf","copy.dxf"],"branch":"main","state":"synced"}));
                finish_load(&mut app, json!({"version":"copied","data":data,"state":"synced"}));
                assert!(!app.tabs[i].git_binding.as_ref().unwrap().stale);
                click(&mut app, "Retry sync");
                assert!(matches!(&app.git_project.pending, Some(Job::Sync(url)) if url == URL));
                reply(&mut app, json!({"state":"synced"}));
            })
            .unwrap()
            .join()
            .unwrap_or_else(|error| std::panic::resume_unwind(error));
    }
}
