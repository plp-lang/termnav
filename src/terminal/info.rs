use std::{collections::BTreeMap, io};

use as2mca_api::responses::{Column, Invisible, RowItem};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{Frame, layout::Rect, widgets::TableState};

use super::records::{Grid, Position, ScrollTarget};
use crate::inspect::Fields;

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

    pub(super) fn state(&self) -> &TableState {
        &self.grid.state
    }

    pub(super) fn selected_value(&self) -> Option<&str> {
        self.grid.selected_value(&self.rows)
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
    const VALUES: [&str; 3] = ["Column", "Value", "Reference"];
    // The same ordinal can identify a visible column and a hidden column.
    let mut values = BTreeMap::<(usize, bool), [&str; VALUES.len()]>::new();
    for item in items {
        let name = item.column_name.as_str();
        let Some((value_index, ordinal, is_hidden)) = [("C_", 1), ("REF", 2), ("U_", 1)]
            .into_iter()
            .find_map(|(prefix, value_index)| {
                let ordinal = name.strip_prefix(prefix)?.parse().ok()?;
                Some((value_index, ordinal, prefix == "U_"))
            })
        else {
            continue;
        };
        let cells = values.entry((ordinal, is_hidden)).or_default();
        if value_index == 1 || cells[0].is_empty() {
            cells[0] = name;
        }
        cells[value_index] = &item.value;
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
        let fields: Vec<_> = table
            .rows
            .iter()
            .map(|row| [row[0].as_str(), row[1].as_str(), row[2].as_str()])
            .collect();

        assert_eq!(
            fields,
            [
                ["C_3", "UnmatchedC", ""],
                ["U_3", "UnmatchedU", ""],
                ["ID", "42", ""],
                ["CLASS_ID", "ACCOUNT", ""],
            ]
        );
    }
}
