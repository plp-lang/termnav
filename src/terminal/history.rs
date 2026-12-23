use as2mca_api::{client::Client, error::Error, responses::Column};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use super::info;
use crate::{
    names::single_line,
    view_records::{SYSTEM_COLUMNS, ViewRecord},
};

pub(super) enum Kind {
    States,
    Values,
}

impl Kind {
    pub(super) fn from_key(key: KeyEvent) -> Option<Self> {
        if key.kind != KeyEventKind::Press
            || !matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT)
        {
            return None;
        }
        match key.code {
            KeyCode::Char('s' | 'S' | 'ы' | 'Ы') => Some(Self::States),
            KeyCode::Char('v' | 'V' | 'м' | 'М') => Some(Self::Values),
            _ => None,
        }
    }

    pub(super) fn request<'a>(
        self,
        row: Option<&'a ViewRecord>,
        column: Option<&'a Column>,
    ) -> Result<Request<'a>, &'static str> {
        let row = row.ok_or("Не выбрана запись")?;
        let object_id = row.object_id()?;
        let class_id = row
            .system_field(SYSTEM_COLUMNS[1])
            .ok_or("В записи отсутствует CLASS_ID объекта")?;
        let column = match self {
            Self::States => None,
            Self::Values => Some(
                column
                    .filter(|column| !column.qual.trim().is_empty())
                    .ok_or("В выбранной колонке отсутствует Qual")?,
            ),
        };
        Ok(Request {
            object_id,
            class_id,
            column,
        })
    }
}

pub(super) struct Request<'a> {
    object_id: i64,
    class_id: &'a str,
    column: Option<&'a Column>,
}

pub(super) struct Screen {
    pub(super) heading: Heading,
    pub(super) table: info::Table,
}

pub(super) struct Heading {
    pub(super) title: &'static str,
    pub(super) column_status: Option<String>,
}

impl Request<'_> {
    pub(super) async fn load(self, client: &Client, session_id: &str) -> Result<Screen, Error> {
        let (heading, value_header, rows) = match self.column {
            None => {
                let rows = client
                    .object_states_history_get(session_id, self.object_id, self.class_id)
                    .await?
                    .into_iter()
                    .map(|item| vec![item.time, item.state_name, item.user_name, item.user_id])
                    .collect();
                (
                    Heading {
                        title: "История состояний",
                        column_status: None,
                    },
                    "Состояние",
                    rows,
                )
            }
            Some(column) => {
                let rows = client
                    .object_values_history_get(
                        session_id,
                        self.object_id,
                        self.class_id,
                        column.qual.trim(),
                    )
                    .await?
                    .into_iter()
                    .map(|item| vec![item.time, item.value, item.user_name, item.user_id])
                    .collect();
                (
                    Heading {
                        title: "История значений",
                        column_status: Some(format!("Колонка: {}", single_line(&column.name))),
                    },
                    "Значение",
                    rows,
                )
            }
        };
        Ok(Screen {
            heading,
            table: info::Table::new(
                vec!["Время", value_header, "Пользователь", "ID пользователя"],
                rows,
            ),
        })
    }
}
