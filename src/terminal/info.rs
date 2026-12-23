use std::{collections::BTreeMap, io};

use as2mca_api::responses::{Class, Column, Invisible, RowItem, View};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{Frame, layout::Rect, widgets::TableState};
use serde::Serialize;
use serde_json::Value;

use super::records::{Grid, Position, ScrollTarget};

pub(super) fn opens(key: KeyEvent) -> bool {
    key.kind == KeyEventKind::Press
        && matches!(
            (key.code, key.modifiers),
            (KeyCode::Char('i' | 'ш'), KeyModifiers::NONE)
                | (
                    KeyCode::Char('I' | 'Ш'),
                    KeyModifiers::NONE | KeyModifiers::SHIFT
                )
        )
}

pub(super) trait Fields: Serialize {
    const HEADERS: &'static [&'static str];

    fn cells(&self) -> io::Result<impl Iterator<Item = String>> {
        let value = serde_json::to_value(self).map_err(io::Error::other)?;
        let mut attributes = match value {
            Value::Object(attributes) => attributes,
            _ => return Err(io::Error::other("Ожидались поля структуры")),
        };
        Ok(Self::HEADERS
            .iter()
            .map(move |field| match attributes.remove(&format!("@{field}")) {
                None | Some(Value::Null) => String::new(),
                Some(Value::String(value)) => value,
                Some(value) => value.to_string(),
            }))
    }
}

impl Fields for Class {
    const HEADERS: &'static [&'static str] = &[
        "ID",
        "Name",
        "BaseClassID",
        "EntityID",
        "IsKernelType",
        "ClassInterface",
        "Flags",
        "MenuCaption",
        "IsAccessible",
        "PadLength",
        "DataSize",
        "DataPrecision",
        "Properties",
        "GroupID",
    ];
}

impl Fields for View {
    const HEADERS: &'static [&'static str] = &[
        "ID",
        "Name",
        "ShortName",
        "IsDefault",
        "Properties",
        "Distance",
        "ObjectRights",
        "ToPrinter",
        "ToFile",
        "OrderBy",
        "Hints",
        "CellStyleScript",
        "SourceID",
        "ExtensionID",
        "FilterMethodShortName",
        "FilterMethodProperties",
    ];
}

impl Fields for Column {
    const HEADERS: &'static [&'static str] = &[
        "Name",
        "Width",
        "Align",
        "Position",
        "Qual",
        "Alias",
        "Base",
        "IsSizeable",
        "IsInvisible",
        "AbilityPerformOperation",
        "IsCellStyle",
        "IsEditable",
        "ReferenceID",
        "TargetClassID",
        "ReferenceType",
        "Logging",
    ];
}

pub(super) struct Table {
    headers: Vec<&'static str>,
    rows: Vec<Vec<String>>,
    grid: Grid,
}

impl Table {
    pub(super) fn new(headers: Vec<&'static str>, rows: Vec<Vec<String>>) -> Self {
        let grid = Grid::new(&headers, &rows, &Position::default());
        Self {
            headers,
            rows,
            grid,
        }
    }

    pub(super) fn list<T: Fields>(rows: &[&T], state: &TableState) -> io::Result<Self> {
        let rows = rows
            .iter()
            .map(|row| Ok(row.cells()?.collect()))
            .collect::<io::Result<_>>()?;
        let mut table = Self::new(T::HEADERS.to_vec(), rows);
        table.grid.state = *state;
        Ok(table)
    }

    pub(super) fn move_selection(&mut self, key: KeyCode) {
        self.grid.move_selection(key, self.rows.len());
    }

    pub(super) fn row_count(&self) -> usize {
        self.rows.len()
    }

    pub(super) fn state(&self) -> &TableState {
        &self.grid.state
    }

    pub(super) fn render(
        &mut self,
        frame: &mut Frame<'_>,
        body: Rect,
        scroll_target: Option<ScrollTarget>,
        scroll_step: usize,
    ) -> Option<ScrollTarget> {
        self.grid.render(
            frame,
            body,
            &self.headers,
            &self.rows,
            scroll_target,
            scroll_step,
        )
    }
}

pub(super) fn record(columns: &[Column], items: &[RowItem]) -> io::Result<Table> {
    const VALUES: [&str; 4] = ["Column", "C Value", "Ref Value", "U Value"];
    // The same ordinal can identify a visible column and a hidden column.
    let mut values = BTreeMap::<(usize, bool), [&str; VALUES.len()]>::new();
    for item in items {
        let name = item.column_name.as_str();
        let Some((index, ordinal, is_hidden)) = ["C_", "REF", "U_"]
            .into_iter()
            .enumerate()
            .find_map(|(index, prefix)| {
                let ordinal = name.strip_prefix(prefix)?.parse().ok()?;
                Some((index, ordinal, prefix == "U_"))
            })
        else {
            continue;
        };
        let cells = values.entry((ordinal, is_hidden)).or_default();
        if index == 0 || cells[0].is_empty() {
            cells[0] = name;
        }
        cells[index + 1] = &item.value;
    }

    let mut rows = Vec::with_capacity(columns.len());
    let mut visible_ordinal = 0;
    let mut hidden_ordinal = 0;
    for column in columns {
        let key = match column.is_invisible {
            Invisible::Visible => {
                visible_ordinal += 1;
                Some((visible_ordinal, false))
            }
            Invisible::Invisible => {
                hidden_ordinal += 1;
                Some((hidden_ordinal, true))
            }
            Invisible::Connection | Invisible::Unknown(_) => None,
        };
        let cells = key.and_then(|key| values.remove(&key)).unwrap_or_default();
        rows.push(
            cells
                .into_iter()
                .map(str::to_owned)
                .chain(column.cells()?)
                .collect(),
        );
    }
    // Some responses carry numbered values without matching column metadata.
    let headers: Vec<_> = VALUES
        .into_iter()
        .chain(Column::HEADERS.iter().copied())
        .collect();
    rows.extend(values.into_values().map(|cells| {
        let mut row: Vec<_> = cells.into_iter().map(str::to_owned).collect();
        row.resize(headers.len(), String::new());
        row
    }));
    for name in crate::view_records::SYSTEM_COLUMNS {
        if let Some(item) = items.iter().rfind(|item| item.column_name == name) {
            let mut row = vec![name.to_owned(), item.value.clone()];
            row.resize(headers.len(), String::new());
            rows.push(row);
        }
    }
    Ok(Table::new(headers, rows))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_keeps_unmatched_visible_hidden_and_system_fields_on_separate_rows() {
        let items = [
            ("C_3", "UnmatchedC"),
            ("U_3", "UnmatchedU"),
            ("ID", "42"),
            ("CLASS_ID", "ACCOUNT"),
        ]
        .map(|(name, value)| RowItem {
            column_name: name.into(),
            value: value.into(),
        });

        let table = record(&[], &items).unwrap();
        let fields: Vec<Vec<_>> = table
            .rows
            .iter()
            .map(|row| {
                row.iter()
                    .map(String::as_str)
                    .filter(|value| !value.is_empty())
                    .collect()
            })
            .collect();

        assert_eq!(
            fields,
            [
                vec!["C_3", "UnmatchedC"],
                vec!["U_3", "UnmatchedU"],
                vec!["ID", "42"],
                vec!["CLASS_ID", "ACCOUNT"],
            ]
        );
    }
}
