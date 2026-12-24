use std::{io, time::Duration};

use as2mca_api::{
    error::Error as ApiError, requests::ObjectBackwardReferencesGet, responses::BackwardReference,
};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{Terminal, backend::Backend};

use super::{Navigation, Session, ViewReference, help, palette::Command, results, show_views};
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
    pub(super) fn screen(&self) -> results::Screen<'_> {
        let headers = [
            "Короткое имя типа",
            "Полное имя типа",
            "Короткое имя реквизита",
            "Полное имя реквизита",
        ];
        let rows = self
            .entries
            .iter()
            .map(|entry| {
                [
                    entry.class_id.as_deref(),
                    entry.class_name.as_deref(),
                    entry.qual.as_deref(),
                    entry.qual_name.as_deref(),
                ]
                .into_iter()
                .map(|value| field(value).unwrap_or_default().to_owned())
                .collect()
            })
            .collect();
        results::Screen {
            title: TITLE,
            section: help::Section::BackwardReferences,
            headers: headers.map(String::from).to_vec(),
            rows,
            empty_message: "Нет ссылающихся объектов",
            footer_status: None,
            references: Some(self),
        }
    }

    pub(super) fn commands(&self, commands: &mut Vec<Command>, row: Option<usize>) {
        if row.and_then(|row| self.target(row)).is_some() {
            commands.extend([
                Command::key(
                    "Выбрать представление ссылающегося класса",
                    "enter",
                    KeyCode::Enter,
                ),
                Command::letter("Открыть фильтр по колонкам представления", "f", 'f'),
            ]);
        }
        commands.push(Command::key(
            "Вернуться к исходной записи",
            "esc",
            KeyCode::Esc,
        ));
    }

    pub(super) fn target(&self, row: usize) -> Option<Target<'_>> {
        let entry = self.entries.get(row)?;
        Some(Target {
            object_id: self.object_id,
            class_id: field(entry.class_id.as_deref())?,
            class_name: field(entry.class_name.as_deref()),
            requisite_qual: field(entry.qual.as_deref())?,
        })
    }
}

pub(super) struct Target<'a> {
    object_id: i64,
    class_id: &'a str,
    class_name: Option<&'a str>,
    requisite_qual: &'a str,
}

impl Target<'_> {
    pub(super) async fn show<B: Backend>(
        self,
        terminal: &mut Terminal<B>,
        session: &Session<'_>,
        edit_filter: bool,
        read_event: &mut impl FnMut(Option<Duration>) -> io::Result<Option<Event>>,
    ) -> io::Result<Navigation>
    where
        B::Error: Send + Sync + 'static,
    {
        let filter = ReferenceFilter {
            referencing: Some(Referencing {
                object_id: self.object_id,
                requisite_qual: self.requisite_qual,
            }),
            ..Default::default()
        };
        Box::pin(show_views(
            terminal,
            session,
            self.class_id,
            self.class_name,
            None,
            Some(ViewReference {
                filter,
                edit_filter,
            }),
            read_event,
        ))
        .await
    }
}
