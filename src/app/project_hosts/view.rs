use super::{format, message, Msg, State, Token};
use crate::app::Message;
use iced::widget::{button, column, row, scrollable, text, text_input, Space};
use iced::{Element, Fill};

impl State {
    pub(in crate::app) fn view(&self) -> Element<'_, Message> {
        macro_rules! label {
            ($attr:literal) => {
                crate::tr!("project-hosts", $attr)
            };
        }
        let select_host = self.hosts.iter().fold(column![].spacing(3), |list, host| {
            let host = host.to_string();
            list.push(button(text(host.clone()).size(13)).on_press(message(Msg::SelectHost(host))))
        });
        let url = text_input(&label!("host-url"), &self.input)
            .on_input(|value| message(Msg::HostInput(value)))
            .on_submit(message(Msg::Connect));
        let token = text_input(&label!("token"), &self.token.0)
            .secure(true)
            .on_input(|value| message(Msg::TokenInput(Token(value))))
            .on_submit(message(Msg::Connect));
        let mut body = column![
            text(label!("host-hint")).size(14),
            row![
                url,
                button(text(label!("connect"))).on_press(message(Msg::Connect))
            ]
            .spacing(8),
            token,
        ]
        .spacing(8);
        if !self.hosts.is_empty() {
            body = body.push(select_host);
        }
        if self.connection.is_some() {
            body = body.push(text(label!("projects")).size(16));
            let projects = self
                .projects
                .iter()
                .fold(column![].spacing(3), |list, project| {
                    let selected = self.project.as_ref() == Some(&project.id);
                    let caption = if selected {
                        format!("✓ {}", project.name)
                    } else {
                        project.name.clone()
                    };
                    list.push(
                        button(text(caption))
                            .on_press(message(Msg::SelectProject(project.id.clone()))),
                    )
                });
            body = body.push(projects).push(
                row![
                    text_input(&label!("new-project"), &self.project_name)
                        .on_input(|name| message(Msg::ProjectName(name))),
                    button(text(label!("create"))).on_press_maybe(
                        (!self.busy && !self.project_name.trim().is_empty())
                            .then(|| message(Msg::Create))
                    ),
                ]
                .spacing(8),
            );
        }
        if self.project.is_some() {
            if self.save_drawing.is_some() {
                body = body.push(text(label!("save-hint")).size(14)).push(
                    row![
                        text_input(&label!("drawing-path"), &self.path)
                            .on_input(|path| message(Msg::PathInput(path))),
                        button(text(label!("save")))
                            .on_press_maybe((!self.busy).then(|| message(Msg::Save))),
                    ]
                    .spacing(8),
                );
            } else {
                body = body.push(text(label!("drawings")).size(16));
                if self.documents.is_empty() && !self.busy && self.status.is_empty() {
                    body = body.push(text(label!("empty")).size(14));
                }
                for drawing in &self.documents {
                    let path = &drawing.path;
                    body = body.push(
                        row![
                            button(text(path).size(14)).on_press_maybe(
                                (!self.busy && format(path).is_some())
                                    .then(|| message(Msg::Open(path.clone())))
                            ),
                            Space::new().width(Fill),
                            text(&drawing.version).size(12),
                            button(text(label!("history")).size(13))
                                .on_press(message(Msg::History(path.clone()))),
                        ]
                        .align_y(iced::Alignment::Center)
                        .spacing(6),
                    );
                }
            }
        }
        if self.busy {
            body = body.push(text(label!("loading")).size(14));
        }
        if !self.status.is_empty() {
            body = body.push(text(&self.status).size(14));
        }
        scrollable(body.padding(12))
            .width(540.0)
            .height(440.0)
            .into()
    }
}
