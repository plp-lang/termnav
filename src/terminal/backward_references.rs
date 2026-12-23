use std::{io, time::Duration};

use as2mca_api::{
    error::Error as ApiError, requests::ObjectBackwardReferencesGet, responses::BackwardReference,
};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    Terminal,
    backend::Backend,
    layout::{Constraint, Layout},
    widgets::{BorderType, Paragraph},
};

use super::{
    Navigation, Session, ViewReference, back_key, data_block,
    exit_confirmation::{ExitConfirmation, KeyAction},
    filter, help, info, interrupted, palette, pipe, render_footer, show_views, view_title,
};
use crate::view_records::{ReferenceFilter, Referencing, SYSTEM_COLUMNS, ViewRecord};

pub(super) const TITLE: &str = "Обратные ссылки";

pub(super) fn opens(key: KeyEvent) -> bool {
    key.kind == KeyEventKind::Press
        && matches!(
            (key.code, key.modifiers),
            (KeyCode::Char('b' | 'и'), KeyModifiers::NONE)
                | (
                    KeyCode::Char('B' | 'И'),
                    KeyModifiers::NONE | KeyModifiers::SHIFT
                )
        )
}

pub(super) struct Request<'a> {
    object_id: i64,
    class_id: &'a str,
}

impl<'a> Request<'a> {
    pub(super) fn new(row: Option<&'a ViewRecord>) -> Result<Self, &'static str> {
        let row = row.ok_or("Не выбрана запись")?;
        Ok(Self {
            object_id: row.object_id()?,
            class_id: row
                .system_field(SYSTEM_COLUMNS[1])
                .ok_or("В записи отсутствует CLASS_ID объекта")?,
        })
    }

    pub(super) async fn load(self, session: &Session<'_>) -> Result<List, ApiError> {
        let entries = session
            .client
            .object_backward_references_get(&ObjectBackwardReferencesGet {
                session_id: session.id,
                object_id: self.object_id,
                class_id: self.class_id,
                reference_class_id: None,
            })
            .await?;
        Ok(List {
            object_id: self.object_id,
            entries,
        })
    }
}

pub(super) struct List {
    object_id: i64,
    entries: Vec<BackwardReference>,
}

fn field(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

impl List {
    pub(super) async fn show<B: Backend>(
        self,
        terminal: &mut Terminal<B>,
        session: &Session<'_>,
        view_names: [&str; 2],
        read_event: &mut impl FnMut(Option<Duration>) -> io::Result<Option<Event>>,
    ) -> io::Result<Navigation>
    where
        B::Error: Send + Sync + 'static,
    {
        let rows = self
            .entries
            .iter()
            .map(|entry| {
                let class_id = field(entry.class_id.as_deref()).unwrap_or_default();
                let qual = field(entry.qual.as_deref()).unwrap_or_default();
                vec![
                    class_id.to_owned(),
                    field(entry.class_name.as_deref())
                        .unwrap_or_default()
                        .to_owned(),
                    qual.to_owned(),
                    field(entry.qual_name.as_deref())
                        .unwrap_or_default()
                        .to_owned(),
                ]
            })
            .collect();
        let mut table = info::Table::new(
            vec![
                "Короткое имя типа",
                "Полное имя типа",
                "Короткое имя реквизита",
                "Полное имя реквизита",
            ],
            rows,
        );
        let mut status = session.notice.take();
        let mut exit = ExitConfirmation::default();
        let mut guide: Option<help::Guide> = None;
        let mut palette = palette::Palette::default();
        loop {
            terminal
                .draw(|frame| {
                    let [area, footer] =
                        Layout::vertical([Constraint::Min(0), Constraint::Length(1)])
                            .areas(frame.area());
                    let (block, _) = data_block(area, 2, BorderType::Thick);
                    let block = block.title(view_title(TITLE, view_names, BorderType::Thick));
                    let body = block.inner(area);
                    frame.render_widget(block, area);
                    if self.entries.is_empty() {
                        frame.render_widget(Paragraph::new("Нет ссылающихся объектов"), body);
                    } else {
                        table.render(frame, body, None, 0);
                    }
                    render_footer(frame, footer, session.connection, status.as_deref());
                    exit.render(frame, area);
                    if let Some(guide) = &mut guide {
                        guide.render(frame, area);
                    }
                    palette.render(frame, frame.area());
                })
                .map_err(io::Error::other)?;

            let Some(event) = read_event(None)? else {
                continue;
            };
            let Event::Key(key) = event else {
                if let Event::Paste(text) = event {
                    palette.paste(&text);
                }
                continue;
            };
            let section = if guide.is_some() {
                help::Section::Help
            } else if exit.is_open() {
                help::Section::Exit
            } else {
                help::Section::BackwardReferences
            };
            let Some(palette::Action::Key(key)) =
                palette.route(key, Some(section), session.pipe.is_some(), |commands| {
                    use palette::Command;
                    match section {
                        help::Section::BackwardReferences => {
                            if let Some(entry) = table
                                .state()
                                .selected()
                                .and_then(|row| self.entries.get(row))
                                && field(entry.class_id.as_deref()).is_some()
                                && field(entry.qual.as_deref()).is_some()
                            {
                                commands.extend([
                                    Command::key(
                                        "Выбрать представление ссылающегося класса",
                                        "enter",
                                        KeyCode::Enter,
                                    ),
                                    Command::letter(
                                        "Открыть фильтр по колонкам представления",
                                        "f",
                                        'f',
                                    ),
                                ]);
                            }
                            commands.push(Command::key(
                                "Вернуться к исходной записи",
                                "esc",
                                KeyCode::Esc,
                            ));
                        }
                        help::Section::Exit => commands.extend(exit.palette_command()),
                        _ => {}
                    }
                })
            else {
                continue;
            };
            if pipe::show_if_requested(session.pipe, key, terminal, session.connection, read_event)?
                || help::route(&mut guide, key, Some(section))
            {
                continue;
            }
            match exit.handle_key(key, false) {
                KeyAction::Quit => return Ok(Navigation::Quit),
                KeyAction::Interrupt => return Err(interrupted()),
                KeyAction::Handled => continue,
                KeyAction::Pass => {}
            }
            if back_key(key) {
                return Ok(Navigation::Back);
            }
            let edit_filter = filter::opens(key);
            let key_input = (key.code, key.modifiers, key.kind);
            match key_input {
                (
                    KeyCode::Up | KeyCode::Down | KeyCode::Left | KeyCode::Right,
                    KeyModifiers::NONE,
                    KeyEventKind::Press | KeyEventKind::Repeat,
                ) => {
                    status = None;
                    table.move_selection(key.code);
                }
                _ if edit_filter
                    || key_input == (KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Press) =>
                {
                    let Some(entry) = table
                        .state()
                        .selected()
                        .and_then(|index| self.entries.get(index))
                    else {
                        continue;
                    };
                    let (Some(class_id), Some(requisite_qual)) = (
                        field(entry.class_id.as_deref()),
                        field(entry.qual.as_deref()),
                    ) else {
                        status = Some("В обратной ссылке отсутствует ClassID или Qual".into());
                        continue;
                    };
                    let filter = ReferenceFilter {
                        referencing: Some(Referencing {
                            object_id: self.object_id,
                            requisite_qual,
                        }),
                        ..Default::default()
                    };
                    if matches!(
                        Box::pin(show_views(
                            terminal,
                            session,
                            class_id,
                            field(entry.class_name.as_deref()),
                            None,
                            Some(ViewReference {
                                filter,
                                edit_filter
                            }),
                            read_event
                        ))
                        .await?,
                        Navigation::Quit
                    ) {
                        return Ok(Navigation::Quit);
                    }
                    status = session.notice.take();
                }
                _ => {}
            }
        }
    }
}
