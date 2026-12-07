//! Messages shared by the editor chrome and the project host picker.

use serde::Deserialize;

#[derive(Clone, Default)]
pub struct Token(pub String);

impl std::fmt::Debug for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted>")
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct HostedDocument {
    pub path: String,
    pub version: String,
}

#[derive(Debug, Clone)]
pub enum HostError {
    Network,
    Status(u16),
    Protocol,
    Drawing(String),
}

#[derive(Debug, Clone)]
pub enum ProjectHostMsg {
    ShowOpen,
    ShowSave,
    ActiveHistory,
    HostInput(String),
    SelectHost(String),
    TokenInput(Token),
    Connect,
    ProjectName(String),
    Create,
    SelectProject(String),
    PathInput(String),
    Open(String),
    Save,
    History(String),
    Projects(u64, Result<Vec<Project>, HostError>),
    Created(u64, Result<Project, HostError>),
    Documents(u64, Result<Vec<HostedDocument>, HostError>),
    Opened(
        u64,
        Box<Result<(crate::loader::OpenedDrawing, String, u64), HostError>>,
    ),
    Saved(u64, Result<String, HostError>),
}
