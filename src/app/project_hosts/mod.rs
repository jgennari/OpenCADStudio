//! First-party editor picker and per-drawing project save state.

mod http;
mod view;

use super::{Message, ModalKind, OpenCADStudio, PendingClose};
use crate::ui::messages::{DocumentFileMsg, TabMsg};
use crate::ui::project_hosts::{HostError, HostedDocument, Project, ProjectHostMsg as Msg, Token};
use iced::Task;
use std::{collections::HashMap, path::PathBuf, sync::Arc};
use url::Url;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Target {
    base: Url,
    project: String,
    path: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Binding {
    target: Target,
    version: String,
}

#[cfg(target_arch = "wasm32")]
impl Binding {
    /// Browser recovery snapshots are local copies, not remote bindings.
    /// Keep two hosted drawings with the same basename from sharing a key.
    pub(super) fn autosave_name(&self) -> String {
        let target = &self.target;
        let identity = http::history(&target.base, &target.project, &target.path);
        let hash = identity
            .as_str()
            .bytes()
            .fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
                (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
            });
        format!("project-{hash:016x}-{}", filename(&target.path))
    }
}

#[derive(Debug, Clone, Copy)]
struct Drawing {
    id: u64,
    generation: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Stamp {
    revision: u64,
    geometry: u64,
    camera: u64,
}

impl Stamp {
    fn of(tab: &super::tab_document::DocumentTab) -> Self {
        Self {
            revision: tab.edit_revision,
            geometry: tab.scene.epochs.geometry_epoch,
            camera: tab.scene.epochs.camera_generation,
        }
    }
}

struct Save {
    drawing: Drawing,
    stamp: Stamp,
    source_path: Option<PathBuf>,
    source_binding: Option<Binding>,
    target: Target,
    close: Option<PendingClose>,
    creating: bool,
}

#[derive(Default)]
pub(super) struct State {
    hosts: Vec<Url>,
    input: String,
    token: Token,
    connection: Option<http::Connection>,
    projects: Vec<Project>,
    project: Option<String>,
    documents: Vec<HostedDocument>,
    project_name: String,
    path: String,
    save_drawing: Option<Drawing>,
    busy: bool,
    request: u64,
    status: String,
    opening: Option<(u64, Target)>,
    saving: HashMap<u64, Save>,
}

const MAX_HOSTS: usize = 8;

impl State {
    pub(super) fn from_preferences(urls: &[String]) -> Self {
        let hosts: Vec<_> = urls
            .iter()
            .filter_map(|url| http::base_url(url))
            .take(MAX_HOSTS)
            .collect();
        let input = hosts.first().map(ToString::to_string).unwrap_or_default();
        Self {
            hosts,
            input,
            ..Self::default()
        }
    }

    pub(super) fn preferences(&self) -> Vec<String> {
        self.hosts.iter().map(ToString::to_string).collect()
    }

    fn invalidate(&mut self) {
        self.request = self.request.wrapping_add(1);
        self.busy = false;
        self.status.clear();
    }

    fn change_host(&mut self, input: String) {
        self.input = input;
        self.token = Token::default();
        self.connection = None;
        self.projects.clear();
        self.project = None;
        self.documents.clear();
        self.invalidate();
    }

    fn start_request(&mut self) -> u64 {
        self.invalidate();
        self.busy = true;
        self.request
    }

    fn selected(&self) -> Option<(http::Connection, String)> {
        Some((self.connection.clone()?, self.project.clone()?))
    }

    pub(super) fn saving(&self, id: u64) -> bool {
        self.saving.contains_key(&id)
    }
}

fn message(msg: Msg) -> Message {
    Message::ProjectHost(msg)
}

fn error_text(error: HostError, creating: bool) -> String {
    match error {
        HostError::Network => crate::tr!("project-hosts", "network-error"),
        HostError::Status(412) if creating => crate::tr!("project-hosts", "already-exists"),
        HostError::Status(412) => crate::tr!("project-hosts", "conflict"),
        HostError::Status(code) => {
            crate::tr!("project-hosts", "status-error", code = code.to_string())
        }
        HostError::Protocol => crate::tr!("project-hosts", "protocol-error"),
        HostError::Drawing(error) => error,
    }
}

fn filename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or_default()
}

fn format(path: &str) -> Option<&'static str> {
    let ext = filename(path).rsplit_once('.')?.1;
    if ext.eq_ignore_ascii_case("dwg") {
        Some("dwg")
    } else if ext.eq_ignore_ascii_case("dxf") {
        Some("dxf")
    } else {
        None
    }
}

fn valid_path(path: &str) -> bool {
    format(path).is_some()
        && !path.contains('\\')
        && !path.chars().any(char::is_control)
        && path.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

impl OpenCADStudio {
    pub(super) fn update_project_host(&mut self, msg: Msg) -> Task<Message> {
        let state = &mut self.project_hosts;
        match msg {
            Msg::ShowOpen | Msg::ShowSave => {
                let wants_save = matches!(msg, Msg::ShowSave);
                self.ribbon.close_app_menu();
                self.doc_tabs_ui.doc_tab_menu = false;
                if self.active_modal.is_some() {
                    return Task::none();
                }
                let tab = &self.tabs[self.active_tab];
                if wants_save
                    && (tab.is_start
                        || self.lifecycle.read_only
                        || self.refuse_block_test_save(self.active_tab))
                {
                    return Task::none();
                }
                let tab = &self.tabs[self.active_tab];
                self.project_hosts.save_drawing = wants_save.then_some(Drawing {
                    id: tab.id,
                    generation: tab.document_generation,
                });
                self.project_hosts.path = if wants_save {
                    let name = tab.tab_display_name();
                    if format(&name).is_some() {
                        name
                    } else {
                        format!("{name}.dwg")
                    }
                } else {
                    String::new()
                };
                self.reset_modal_geometry();
                self.active_modal = Some(ModalKind::ProjectHosts);
                if !wants_save {
                    if let Some(project) = self.project_hosts.project.clone() {
                        return self.update_project_host(Msg::SelectProject(project));
                    }
                }
            }
            Msg::ActiveHistory => {
                self.doc_tabs_ui.doc_tab_menu = false;
                if let Some(binding) = self.tabs[self.active_tab].project_binding() {
                    return self.project_history(&binding.target);
                }
            }
            Msg::HostInput(value) => {
                if state.input != value {
                    state.change_host(value);
                }
            }
            Msg::SelectHost(value) => {
                if state.input != value {
                    state.change_host(value);
                }
            }
            Msg::TokenInput(value) => state.token = value,
            Msg::Connect => {
                let Some(base) = http::base_url(&state.input) else {
                    state.status = crate::tr!("project-hosts", "invalid-host");
                    return Task::none();
                };
                let connection = http::Connection {
                    base: base.clone(),
                    token: std::mem::take(&mut state.token),
                };
                state.input = base.to_string();
                state.connection = Some(connection.clone());
                state.projects.clear();
                state.project = None;
                state.documents.clear();
                let ticket = state.start_request();
                return Task::perform(async move { connection.projects().await }, move |result| {
                    message(Msg::Projects(ticket, result))
                });
            }
            Msg::ProjectName(value) => state.project_name = value,
            Msg::Create => {
                let Some(connection) = state.connection.clone().filter(|_| !state.busy) else {
                    return Task::none();
                };
                let name = state.project_name.trim().to_owned();
                if name.is_empty() {
                    return Task::none();
                }
                let ticket = state.start_request();
                return Task::perform(
                    async move { connection.create(&name).await },
                    move |result| message(Msg::Created(ticket, result)),
                );
            }
            Msg::SelectProject(id) => {
                if !state.projects.iter().any(|project| project.id == id) {
                    return Task::none();
                }
                let Some(connection) = state.connection.clone() else {
                    return Task::none();
                };
                state.project = Some(id.clone());
                state.documents.clear();
                let ticket = state.start_request();
                return Task::perform(
                    async move { connection.documents(&id).await },
                    move |result| message(Msg::Documents(ticket, result)),
                );
            }
            Msg::PathInput(path) => state.path = path,
            Msg::Projects(ticket, result) if ticket == state.request => {
                state.busy = false;
                match result {
                    Ok(projects) => {
                        state.projects = projects;
                        if let Some(base) = state.connection.as_ref().map(|c| c.base.clone()) {
                            state.hosts.retain(|host| *host != base);
                            state.hosts.insert(0, base);
                            state.hosts.truncate(MAX_HOSTS);
                            self.save_config();
                        }
                    }
                    Err(error) => {
                        state.connection = None;
                        state.status = error_text(error, false);
                    }
                }
            }
            Msg::Created(ticket, result) if ticket == state.request => {
                state.busy = false;
                match result {
                    Ok(project) => {
                        let id = project.id.clone();
                        state.projects.push(project);
                        state.project_name.clear();
                        return self.update_project_host(Msg::SelectProject(id));
                    }
                    Err(error) => state.status = error_text(error, false),
                }
            }
            Msg::Documents(ticket, result) if ticket == state.request => {
                state.busy = false;
                match result {
                    Ok(documents) => state.documents = documents,
                    Err(error) => state.status = error_text(error, false),
                }
            }
            Msg::History(path) => {
                if let Some((connection, project)) = state.selected() {
                    return self.project_history(&Target {
                        base: connection.base,
                        project,
                        path,
                    });
                }
            }
            Msg::Open(path) => return self.open_project_drawing(path),
            Msg::Opened(id, result) => return self.finish_project_open(id, *result),
            Msg::Save => {
                let Some((connection, project)) = state.selected().filter(|_| !state.busy) else {
                    return Task::none();
                };
                let Some(drawing) = state.save_drawing else {
                    return Task::none();
                };
                let path = state.path.clone();
                if !valid_path(&path) {
                    state.status = crate::tr!("project-hosts", "invalid-path");
                    return Task::none();
                }
                let Some(i) = self.project_drawing_index(drawing) else {
                    self.project_hosts.status = crate::tr!("project-hosts", "drawing-changed");
                    return Task::none();
                };
                let target = Target {
                    base: connection.base.clone(),
                    project,
                    path,
                };
                return self.start_project_save(i, connection, target, None, None);
            }
            Msg::Saved(id, result) => return self.finish_project_save(id, result),
            _ => {}
        }
        Task::none()
    }

    fn project_drawing_index(&self, drawing: Drawing) -> Option<usize> {
        self.tabs
            .iter()
            .position(|tab| tab.id == drawing.id && tab.document_generation == drawing.generation)
    }

    fn project_history(&self, target: &Target) -> Task<Message> {
        let url = http::history(&target.base, &target.project, &target.path);
        crate::sys::open_url(url.as_str(), self.windows.main_window)
    }

    fn open_project_drawing(&mut self, path: String) -> Task<Message> {
        if self.file_jobs.opening.is_some() || self.project_hosts.busy || !valid_path(&path) {
            return Task::none();
        }
        let Some((connection, project)) = self.project_hosts.selected() else {
            return Task::none();
        };
        let target = Target {
            base: connection.base.clone(),
            project,
            path,
        };
        if let Some(i) = self
            .tabs
            .iter()
            .position(|tab| tab.project_binding().is_some_and(|b| b.target == target))
        {
            self.close_active_modal();
            return self.update(Message::Tab(TabMsg::Switch(i)));
        }
        // A first save may be creating this exact target. Don't open a second
        // tab onto it before that save has been acknowledged.
        if self
            .project_hosts
            .saving
            .values()
            .any(|save| save.target == target)
        {
            self.project_hosts.status = crate::tr!("project-hosts", "save-in-progress");
            return Task::none();
        }
        let name = filename(&target.path).to_owned();
        let progress = Arc::new(crate::io::OpenProgressState::new(super::OPEN_PHASE_READING));
        let id = self.next_open_id();
        self.file_jobs.opening = Some(super::OpenProgress {
            id,
            name: name.clone(),
            source_path: None,
            size_bytes: 0,
            state: progress.clone(),
            started: iced::time::Instant::now(),
            recovery_error: None,
            recovery_read_stats: None,
            #[cfg(target_arch = "wasm32")]
            recovery_bytes: None,
            #[cfg(not(target_arch = "wasm32"))]
            fingerprint: None,
        });
        self.project_hosts.opening = Some((id, target.clone()));
        self.close_active_modal();
        Task::perform(
            async move {
                let (bytes, version) = connection.open(&target.project, &target.path).await?;
                let len = bytes.len() as u64;
                #[cfg(not(target_arch = "wasm32"))]
                let result = http::worker(move || {
                    crate::loader::open_project_bytes(name, bytes, progress)
                        .map_err(|e| HostError::Drawing(e.message))
                })
                .await?;
                #[cfg(target_arch = "wasm32")]
                let result = crate::loader::open_project_bytes(name, bytes, progress)
                    .await
                    .map_err(|e| HostError::Drawing(e.message))?;
                Ok((result, version, len))
            },
            move |result| message(Msg::Opened(id, Box::new(result))),
        )
    }

    fn finish_project_open(
        &mut self,
        id: u64,
        result: Result<(crate::loader::OpenedDrawing, String, u64), HostError>,
    ) -> Task<Message> {
        if self
            .project_hosts
            .opening
            .as_ref()
            .map(|(ticket, _)| *ticket)
            != Some(id)
        {
            return Task::none();
        }
        let (_, target) = self.project_hosts.opening.take().unwrap();
        let Some(opening) = self
            .file_jobs
            .opening
            .as_mut()
            .filter(|opening| opening.id == id)
        else {
            return Task::none();
        };
        match result {
            Ok((drawing, version, size)) => {
                opening.size_bytes = size;
                self.install_opened_drawing(drawing, Some(Binding { target, version }))
            }
            Err(HostError::Drawing(error)) => self.update(Message::DocumentFile(
                DocumentFileMsg::FileOpened(id, Err(crate::io::OpenLoadError::from(error))),
            )),
            Err(error) => {
                self.file_jobs.opening.take();
                let error = error_text(error, false);
                self.command_line.push_error(&error);
                self.project_hosts.status = error;
                let task = self.drain_pending_open();
                if self.file_jobs.opening.is_none() && self.active_modal.is_none() {
                    self.reset_modal_geometry();
                    self.active_modal = Some(ModalKind::ProjectHosts);
                }
                task
            }
        }
    }

    pub(super) fn save_all_tracked_projects(&mut self) -> Task<Message> {
        let tracked: Vec<_> = self
            .tabs
            .iter()
            .enumerate()
            .filter(|(_, tab)| tab.dirty && tab.project_binding().is_some())
            .map(|(i, _)| i)
            .collect();
        Task::batch(
            tracked
                .into_iter()
                .filter_map(|i| self.save_tracked_project(i, None)),
        )
    }

    pub(super) fn save_tracked_project(
        &mut self,
        i: usize,
        close: Option<PendingClose>,
    ) -> Option<Task<Message>> {
        let binding = self.tabs[i].project_binding()?.clone();
        if self.tabs[i].recovery_save_as_required {
            self.command_line
                .push_error(&crate::tr!("project-hosts", "recovery-copy"));
            return Some(Task::none());
        }
        let Some(connection) = self
            .project_hosts
            .connection
            .as_ref()
            .filter(|c| c.base == binding.target.base)
            .cloned()
        else {
            self.command_line
                .push_error(&crate::tr!("project-hosts", "reconnect"));
            return Some(Task::none());
        };
        Some(self.start_project_save(i, connection, binding.target, Some(binding.version), close))
    }

    fn start_project_save(
        &mut self,
        i: usize,
        connection: http::Connection,
        target: Target,
        version: Option<String>,
        close: Option<PendingClose>,
    ) -> Task<Message> {
        if self.lifecycle.read_only || self.tabs[i].is_start || self.refuse_block_test_save(i) {
            return Task::none();
        }
        let id = self.tabs[i].id;
        let busy = self.project_hosts.saving(id)
            || self
                .project_hosts
                .saving
                .values()
                .any(|save| save.target == target);
        #[cfg(not(target_arch = "wasm32"))]
        let busy = busy || self.file_jobs.active_save_jobs.contains_key(&id);
        #[cfg(target_arch = "wasm32")]
        let busy = busy || crate::io::fs_access::web_save_in_flight() == Some(id);
        if busy {
            self.command_line
                .push_info(&crate::tr!("project-hosts", "save-in-progress"));
            self.project_hosts.status = crate::tr!("project-hosts", "save-in-progress");
            return Task::none();
        }
        let Some(ext) = format(&target.path) else {
            return Task::none();
        };
        // Keep the native Save As loss protection. A server write cannot be
        // undone locally, so refuse a lossy conversion rather than silently
        // skipping the desktop format confirmation.
        let cad_version = self.tabs[i].scene.session.document.version;
        if self.tabs[i].ifccad_session.is_some()
            || self
                .conversion_losses_to_confirm(i, ext, cad_version)
                .is_some()
        {
            let error = crate::tr!("project-hosts", "conversion-loss");
            self.command_line.push_error(&error);
            self.project_hosts.status = error;
            return Task::none();
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.prepare_native_save(i);
        #[cfg(target_arch = "wasm32")]
        {
            self.tabs[i].scene.update_fields(2, None);
            self.sync_view_state_for_save(i);
            super::update::util::sync_annotation_scale_header(&mut self.tabs[i].scene);
            self.stamp_header_sysvars(i);
            self.sync_solid_models_for_save(i);
            self.tabs[i].scene.sync_native_parametric_graph();
        }
        let tab = &self.tabs[i];
        let mut snapshot = tab.document_for_save();
        snapshot.source_path = Some(target.path.clone());
        let save = Save {
            drawing: Drawing {
                id,
                generation: tab.document_generation,
            },
            stamp: Stamp::of(tab),
            source_path: tab.current_path.clone(),
            source_binding: tab.project_binding().cloned(),
            target: target.clone(),
            close: close.clone(),
            creating: version.is_none(),
        };
        self.project_hosts.saving.insert(id, save);
        let mut tasks = Vec::new();
        if self.active_modal == Some(ModalKind::ProjectHosts) {
            self.close_active_modal();
        }
        if let Some(close) = close {
            self.pending.pending_close = Some(close);
            tasks.push(self.close_unsaved_dialog_window());
        }
        tasks.push(Task::perform(
            async move {
                #[cfg(not(target_arch = "wasm32"))]
                let bytes = http::worker(move || {
                    let prepared = crate::io::prepare_document_for_save(snapshot, cad_version);
                    ocs_save::serialize_document(&prepared, ext).map_err(HostError::Drawing)
                })
                .await?;
                #[cfg(target_arch = "wasm32")]
                let bytes = {
                    let prepared = crate::io::prepare_document_for_save(snapshot, cad_version);
                    crate::io::serialize_prepared_document(&prepared, ext, false, None)
                        .await
                        .map_err(HostError::Drawing)?
                };
                connection
                    .save(&target.project, &target.path, version.as_deref(), bytes)
                    .await
            },
            move |result| message(Msg::Saved(id, result)),
        ));
        Task::batch(tasks)
    }

    fn finish_project_save(&mut self, id: u64, result: Result<String, HostError>) -> Task<Message> {
        let Some(save) = self.project_hosts.saving.remove(&id) else {
            return Task::none();
        };
        let i = self.project_drawing_index(save.drawing).filter(|&i| {
            self.tabs[i].current_path == save.source_path
                && self.tabs[i].project_binding() == save.source_binding.as_ref()
        });
        let mut current = false;
        #[cfg(target_arch = "wasm32")]
        let mut cleanup = Task::none();
        #[cfg(not(target_arch = "wasm32"))]
        let cleanup = Task::none();
        match result {
            Ok(version) => {
                let path = save.target.path.clone();
                if let Some(i) = i {
                    #[cfg(not(target_arch = "wasm32"))]
                    let old_autosave = self.autosave_target(i);
                    #[cfg(target_arch = "wasm32")]
                    let old_autosave = Self::web_autosave_key(&self.tabs[i]);
                    let tab = &mut self.tabs[i];
                    current = Stamp::of(tab) == save.stamp;
                    // Advance the server validator even if an edit was made
                    // while the request ran. The next save is based on this
                    // durable revision, not on the original download.
                    tab.project_host = Some(Binding {
                        target: save.target,
                        version,
                    });
                    tab.tab_title = filename(&path).to_owned();
                    tab.current_path = None;
                    tab.recovery_save_as_required = false;
                    tab.scene.session.document.source_path = Some(path.clone());
                    #[cfg(not(target_arch = "wasm32"))]
                    {
                        tab.edit_lease = None;
                        tab.disk_fingerprint = None;
                        tab.edit_lock_conflict = false;
                    }
                    #[cfg(target_arch = "wasm32")]
                    crate::io::fs_access::drop_handle(id);
                    if current {
                        tab.dirty = false;
                        tab.scene.note_tables_saved();
                    } else {
                        tab.dirty = true;
                    }
                    if current {
                        #[cfg(not(target_arch = "wasm32"))]
                        {
                            let _ = std::fs::remove_file(old_autosave);
                        }
                        #[cfg(target_arch = "wasm32")]
                        {
                            let new_autosave = Self::web_autosave_key(&self.tabs[i]);
                            let keys = [old_autosave, new_autosave];
                            if self.web.web_autosave_in_flight {
                                self.web.web_autosave_clear_after.extend(keys);
                            } else {
                                cleanup = Task::perform(
                                    async move {
                                        for key in keys {
                                            let _ = crate::io::web_autosave::remove(&key).await;
                                        }
                                    },
                                    |_| Message::Noop,
                                );
                            }
                        }
                    }
                    #[cfg(target_arch = "wasm32")]
                    self.persist_web_session();
                }
                self.command_line
                    .push_output(crate::tr!("project-hosts", "saved", path = path).as_ref());
            }
            Err(error) => self
                .command_line
                .push_error(&error_text(error, save.creating)),
        }
        let continuation = match (save.close, self.pending.pending_close.clone()) {
            (Some(PendingClose::Tab(expected)), Some(PendingClose::Tab(actual)))
                if expected == actual =>
            {
                if current {
                    self.pending.pending_close = None;
                    let close = self.update(Message::Tab(TabMsg::Close(actual)));
                    Task::batch([close, self.continue_tab_close_queue()])
                } else {
                    self.open_unsaved_dialog_window()
                }
            }
            (Some(PendingClose::Quit), Some(PendingClose::Quit)) => {
                if current && self.file_prompts_on_command_line() {
                    self.pending.pending_close = None;
                    self.exit_from_command_line()
                } else if current && !self.tabs.iter().any(|tab| tab.dirty) {
                    self.pending.pending_close = None;
                    self.exit_app()
                } else {
                    self.open_unsaved_dialog_window()
                }
            }
            _ => Task::none(),
        };
        Task::batch([cleanup, continuation])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tab_document::DocumentTab;

    fn target(path: &str) -> Target {
        Target {
            base: http::base_url("https://example.test/team").unwrap(),
            project: "opaque/id".to_owned(),
            path: path.to_owned(),
        }
    }

    fn pending(tab: &DocumentTab, target: Target) -> Save {
        Save {
            drawing: Drawing {
                id: tab.id,
                generation: tab.document_generation,
            },
            stamp: Stamp::of(tab),
            source_path: tab.current_path.clone(),
            source_binding: tab.project_binding().cloned(),
            target,
            close: None,
            creating: tab.project_binding().is_none(),
        }
    }

    #[test]
    fn host_change_drops_credentials_and_invalidates_inflight_picker_results() {
        let mut state = State::from_preferences(&["https://example.test/team".into()]);
        let base = http::base_url(&state.input).unwrap();
        state.connection = Some(http::Connection {
            base,
            token: Token("not-for-the-other-host".into()),
        });
        state.token = Token("not-yet-submitted".into());
        let ticket = state.start_request();
        state.change_host("https://other.example.test".into());
        assert!(state.connection.is_none());
        assert!(state.token.0.is_empty());
        assert_ne!(ticket, state.request);
        assert_eq!(state.preferences(), ["https://example.test/team"]);
    }

    #[test]
    fn save_ack_updates_only_its_drawing_and_does_not_clear_new_edits() {
        let mut app = OpenCADStudio::new_for_test();
        app.tabs.push(DocumentTab::new_drawing(1));
        app.tabs.push(DocumentTab::new_drawing(2));
        app.active_tab = 2;
        let destination = target("sub/a.dwg");
        app.tabs[1].dirty = true;
        app.tabs[2].dirty = true;
        let id = app.tabs[1].id;
        app.project_hosts
            .saving
            .insert(id, pending(&app.tabs[1], destination.clone()));
        app.tabs[1].edit_revision += 1;
        let _ = app.finish_project_save(id, Ok("first".into()));
        let binding = app.tabs[1].project_binding().unwrap();
        assert_eq!(binding.target, destination);
        assert_eq!(binding.version, "first");
        assert!(app.tabs[1].dirty);
        assert!(app.tabs[2].dirty);
        assert!(app.tabs[2].project_binding().is_none());
        assert_eq!(app.active_tab, 2);

        app.project_hosts
            .saving
            .insert(id, pending(&app.tabs[1], destination.clone()));
        let _ = app.finish_project_save(id, Err(HostError::Status(412)));
        assert_eq!(app.tabs[1].project_binding().unwrap().version, "first");
        assert!(app.tabs[1].dirty);

        app.project_hosts
            .saving
            .insert(id, pending(&app.tabs[1], destination));
        let _ = app.finish_project_save(id, Ok("second".into()));
        assert_eq!(app.tabs[1].project_binding().unwrap().version, "second");
        assert!(!app.tabs[1].dirty);
    }

    #[test]
    fn save_ack_does_not_associate_a_replaced_document() {
        let mut app = OpenCADStudio::new_for_test();
        app.tabs.push(DocumentTab::new_drawing(1));
        let id = app.tabs[1].id;
        app.project_hosts
            .saving
            .insert(id, pending(&app.tabs[1], target("a.dxf")));
        app.tabs[1].document_generation += 1;
        app.tabs[1].dirty = true;
        let _ = app.finish_project_save(id, Ok("durable".into()));
        assert!(app.tabs[1].project_binding().is_none());
        assert!(app.tabs[1].dirty);
    }
}
