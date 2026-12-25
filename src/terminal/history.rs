use as2mca_api::{client::Client, error::Error, responses::Column};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use super::{help, results};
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
            Self::Values => {
                let column = column.ok_or("В выбранной колонке отсутствует Qual")?;
                let qual = column
                    .qual
                    .as_deref()
                    .map(str::trim)
                    .filter(|qual| !qual.is_empty())
                    .ok_or("В выбранной колонке отсутствует Qual")?;
                Some((&column.name[..], qual))
            }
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
    column: Option<(&'a str, &'a str)>,
}

impl Request<'_> {
    pub(super) async fn load(
        self,
        client: &Client,
        session_id: &str,
    ) -> Result<results::Screen<'static>, Error> {
        let (title, column_status, value_header, rows) = match self.column {
            None => {
                let rows = client
                    .object_states_history_get(session_id, self.object_id, self.class_id)
                    .await?
                    .into_iter()
                    .map(|item| vec![item.time, item.state_name, item.user_name, item.user_id])
                    .collect();
                ("История состояний", None, "Состояние", rows)
            }
            Some((column_name, qual)) => {
                let rows = client
                    .object_values_history_get(session_id, self.object_id, self.class_id, qual)
                    .await?
                    .into_iter()
                    .map(|item| vec![item.time, item.value, item.user_name, item.user_id])
                    .collect();
                (
                    "История значений",
                    Some(format!("Колонка: {}", single_line(column_name))),
                    "Значение",
                    rows,
                )
            }
        };
        Ok(results::Screen {
            title,
            section: help::Section::History,
            headers: ["Время", value_header, "Пользователь", "ID пользователя"]
                .map(String::from)
                .to_vec(),
            rows,
            empty_message: "История пуста",
            footer_status: column_status,
            references: None,
        })
    }
}
