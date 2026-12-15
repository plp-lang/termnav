use std::{
    io,
    time::{Duration, Instant},
};

use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame, Terminal,
    backend::Backend,
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::Span,
    widgets::{Paragraph, Row, Table, TableState, Wrap},
};

use super::{
    COLUMN_SPACING, NAME_SCROLL_DELAY, NAME_SCROLL_INTERVAL, back_key, count_key,
    exit_confirmation::{ExitConfirmation, KeyAction},
    export_dialog, filter, help, info, interrupted, move_selection, refresh_key, render_footer,
    render_scrolling_cell,
};
use crate::{
    names::single_line,
    view_records::{ReferenceFilter, ViewRecords},
};

const MAX_COLUMN_WIDTH: usize = 24;
const GRID_AXIS_STYLE: Style = Style::new().add_modifier(Modifier::BOLD);
const SELECTED_CELL_STYLE: Style =
    GRID_AXIS_STYLE.add_modifier(Modifier::REVERSED.union(Modifier::UNDERLINED));
const RECORDS_HINT: &str = "f · e · h · n — фильтр, экспорт, справка, подсчёт";
const EMPTY_RECORDS_HINT: &str = "f · e · h · n | Нет записей";

pub(super) enum Action<'a> {
    Back,
    Quit,
    Refresh,
    Count,
    Filter {
        row: Option<usize>,
        column: usize,
    },
    OpenReference {
        class_id: &'a str,
        filter: ReferenceFilter<'a>,
    },
}

#[derive(Default)]
pub(super) struct Position {
    pub(super) row: usize,
    offset: usize,
    pub(super) column: usize,
    first_column: usize,
}

impl Position {
    pub(super) fn reset_row(&mut self) {
        self.row = 0;
        self.offset = 0;
    }
}

#[derive(Default)]
pub(super) struct Messages<'a> {
    pub(super) status: Option<&'a str>,
    pub(super) count: Option<&'a str>,
    pub(super) filtered: bool,
}

pub(super) fn browse<'a, B: Backend>(
    terminal: &mut Terminal<B>,
    title: &str,
    records: Result<&'a ViewRecords, &str>,
    messages: Messages<'_>,
    position: &mut Position,
    connection: &str,
    mut read_event: impl FnMut(Option<Duration>) -> io::Result<Option<Event>>,
) -> io::Result<Action<'a>>
where
    B::Error: Send + Sync + 'static,
{
    let filter_status = if messages.filtered {
        " · Фильтр активен"
    } else {
        ""
    };
    let heading = format!("Записи: {title}{filter_status}");
    let mut grid = records.map(|records| {
        (
            records,
            Grid::new(&records.headers, &records.rows, position),
        )
    });
    let mut popup = messages.count.map(help::Popup::count);
    let mut details: Option<info::Table> = None;
    let mut export: Option<export_dialog::Dialog> = None;
    let mut exit = ExitConfirmation::default();
    let mut export_status = None;
    let mut scroll_target = None;
    let mut scroll_step = 0;
    let mut scroll_deadline = Instant::now();
    loop {
        let mut next_target = None;
        terminal
            .draw(|frame| {
                let [title, body, footer] = Layout::vertical([
                    Constraint::Length(1),
                    Constraint::Fill(1),
                    Constraint::Length(1),
                ])
                .areas(frame.area());
                let title_text = if details.is_some() {
                    "Инспектор колонок"
                } else {
                    heading.as_str()
                };
                frame.render_widget(Paragraph::new(title_text), title);
                let hint = match (&mut details, &mut grid) {
                    (Some(details), _) => {
                        next_target = details.render(frame, body, scroll_target, scroll_step);
                        "↑/↓/←/→ — прокрутка · I / Esc — закрыть · h — горячие клавиши"
                    }
                    (_, Ok((_, grid))) if grid.widths.is_empty() => {
                        frame.render_widget(Paragraph::new("Нет колонок"), body);
                        RECORDS_HINT
                    }
                    (_, Ok((records, grid))) => {
                        let (offset, first_column) = (grid.state.offset(), grid.first_column);
                        next_target = grid.render(
                            frame,
                            body,
                            &records.headers,
                            &records.rows,
                            scroll_target,
                            scroll_step,
                        );
                        if popup.is_some() || export.is_some() || exit.is_open() {
                            *grid.state.offset_mut() = offset;
                            grid.first_column = first_column;
                        }
                        if records.rows.is_empty() {
                            EMPTY_RECORDS_HINT
                        } else {
                            RECORDS_HINT
                        }
                    }
                    (_, Err(message)) => {
                        frame.render_widget(
                            Paragraph::new(*message).wrap(Wrap { trim: true }),
                            body,
                        );
                        help::HINT
                    }
                };
                let hint = if grid.is_ok() && details.is_none() {
                    export_status.as_deref().or(messages.status).unwrap_or(hint)
                } else {
                    hint
                };
                render_footer(frame, footer, hint, connection);
                let mut popup_area = frame.area();
                if !connection.is_empty() {
                    popup_area.height = popup_area.height.saturating_sub(footer.height);
                }
                if let Some(popup) = &mut popup {
                    popup.render(frame, popup_area);
                }
                if !exit.is_open()
                    && let (Some(dialog), Ok(records)) = (&export, records)
                {
                    dialog.render(frame, popup_area, records.rows.len());
                }
                exit.render(
                    frame,
                    if popup_area.is_empty() {
                        frame.area()
                    } else {
                        popup_area
                    },
                );
            })
            .map_err(io::Error::other)?;

        if next_target != scroll_target {
            scroll_target = next_target;
            scroll_step = 0;
            scroll_deadline = Instant::now() + NAME_SCROLL_DELAY;
        }
        let timeout = scroll_target
            .filter(|_| popup.is_none() && export.is_none() && !exit.is_open())
            .map(|_| scroll_deadline.saturating_duration_since(Instant::now()));
        let Some(input) = read_event(timeout)? else {
            scroll_step += 1;
            scroll_deadline = Instant::now() + NAME_SCROLL_INTERVAL;
            continue;
        };
        let Event::Key(key) = input else {
            if matches!(input, Event::Resize(..)) {
                scroll_target = None;
            }
            continue;
        };
        if key.kind == KeyEventKind::Release
            || (key.kind == KeyEventKind::Repeat && key.code == KeyCode::Esc)
        {
            continue;
        }
        match exit.handle_key(key, false) {
            KeyAction::Quit => return Ok(Action::Quit),
            KeyAction::Interrupt => return Err(interrupted()),
            KeyAction::Handled => {
                if !exit.is_open() {
                    scroll_deadline = Instant::now() + NAME_SCROLL_INTERVAL;
                }
                continue;
            }
            KeyAction::Pass => {}
        }
        if let (Some(dialog), Ok(records)) = (&mut export, records) {
            match dialog.handle_key(key, records) {
                export_dialog::Action::Continue => continue,
                export_dialog::Action::Saved(path) => {
                    export_status = Some(format!("Сохранено: {}", path.display()));
                }
                export_dialog::Action::Cancel => {}
            }
            export = None;
            scroll_deadline = Instant::now() + NAME_SCROLL_INTERVAL;
            continue;
        }
        if let Some(window) = &mut popup {
            if window.handle_key(key) {
                popup = None;
                scroll_deadline = Instant::now() + NAME_SCROLL_INTERVAL;
            }
            continue;
        }
        if help::Popup::opens(key) {
            let page = if details.is_some() {
                help::Page::RecordInfo
            } else {
                help::Page::Records
            };
            popup = Some(help::Popup::new(page));
            continue;
        }
        if let Some(table) = &mut details {
            if info::opens(key) || back_key(key) {
                details = None;
                scroll_target = None;
            } else {
                table.move_selection(key.code);
            }
            continue;
        }
        if info::opens(key)
            && let Ok((records, grid)) = &grid
            && (!records.columns.is_empty() || grid.state.selected().is_some())
        {
            let items = grid
                .state
                .selected()
                .map(|row| records.rows[row].items.as_slice())
                .unwrap_or_default();
            details = Some(info::record(&records.columns, items)?);
            scroll_target = None;
            continue;
        }
        if records.is_ok() && export_dialog::Dialog::opens(key) {
            export = Some(export_dialog::Dialog::new(title));
            export_status = None;
            continue;
        }
        match key.code {
            _ if filter::opens(key)
                && let Ok((_, grid)) = &grid
                && !grid.widths.is_empty() =>
            {
                *position = grid.position();
                return Ok(Action::Filter {
                    row: grid.state.selected(),
                    column: grid.column,
                });
            }
            _ if count_key(key)
                && let Ok((_, grid)) = &grid =>
            {
                *position = grid.position();
                return Ok(Action::Count);
            }
            KeyCode::Enter
                if key.kind == KeyEventKind::Press
                    && key.modifiers == KeyModifiers::NONE
                    && let Ok((records, grid)) = &grid
                    && let Some(row) = grid.state.selected() =>
            {
                if let Some((class_id, filter)) = records.reference_at(row, grid.column) {
                    *position = grid.position();
                    return Ok(Action::OpenReference { class_id, filter });
                }
                if let Some((title, value)) = records
                    .headers
                    .get(grid.column)
                    .zip(records.rows[row].cells.get(grid.column))
                {
                    popup = Some(help::Popup::value(title, value));
                }
            }
            _ if back_key(key) => return Ok(Action::Back),
            _ if refresh_key(key) => {
                if let Ok((_, grid)) = &grid {
                    *position = grid.position();
                }
                return Ok(Action::Refresh);
            }
            code => {
                if let Ok((records, grid)) = &mut grid {
                    grid.move_selection(code, records.rows.len());
                }
            }
        }
    }
}

pub(super) type ScrollTarget = (usize, usize, u16);

pub(super) struct Grid {
    widths: Vec<u16>,
    pub(super) state: TableState,
    first_column: usize,
    column: usize,
}

impl Grid {
    pub(super) fn new(
        headers: &[impl AsRef<str>],
        rows: &[impl AsRef<[String]>],
        position: &Position,
    ) -> Self {
        let mut widths: Vec<_> = headers
            .iter()
            .map(|text| column_width(text.as_ref()))
            .collect();
        for row in rows {
            for (width, value) in widths.iter_mut().zip(row.as_ref()) {
                *width = (*width).max(column_width(value));
            }
        }
        let row = position.row.min(rows.len().saturating_sub(1));
        let column = position.column.min(widths.len().saturating_sub(1));
        Self {
            widths,
            state: TableState::new()
                .with_selected((!rows.is_empty()).then_some(row))
                .with_offset(position.offset.min(row)),
            first_column: position.first_column.min(column),
            column,
        }
    }

    pub(super) fn position(&self) -> Position {
        Position {
            row: self.state.selected().unwrap_or_default(),
            offset: self.state.offset(),
            column: self.column,
            first_column: self.first_column,
        }
    }

    pub(super) fn selected_width(&self, width: u16) -> u16 {
        self.widths[self.column].min(width)
    }

    pub(super) fn move_selection(&mut self, key: KeyCode, row_count: usize) {
        match key {
            KeyCode::Left => self.column = self.column.saturating_sub(1),
            KeyCode::Right if self.column + 1 < self.widths.len() => self.column += 1,
            _ => move_selection(&mut self.state, key, row_count),
        }
    }

    fn visible_widths(&mut self, width: u16) -> Vec<u16> {
        self.first_column = self.first_column.min(self.column);
        let mut remaining = width;
        // Make room for the focused column and as many preceding columns as fit.
        for index in (self.first_column..=self.column).rev() {
            let column_width = self.widths[index].min(width);
            if column_width > remaining {
                self.first_column = index + 1;
                break;
            }
            remaining = remaining
                .saturating_sub(column_width)
                .saturating_sub(COLUMN_SPACING);
        }

        let mut remaining = width;
        let mut visible = Vec::new();
        for &column_width in &self.widths[self.first_column..] {
            let column_width = column_width.min(width);
            if column_width > remaining {
                break;
            }
            visible.push(column_width);
            remaining = remaining
                .saturating_sub(column_width)
                .saturating_sub(COLUMN_SPACING);
        }
        visible
    }

    pub(super) fn render(
        &mut self,
        frame: &mut Frame<'_>,
        body: Rect,
        headers: &[impl AsRef<str>],
        rows: &[impl AsRef<[String]>],
        scroll_target: Option<ScrollTarget>,
        scroll_step: usize,
    ) -> Option<ScrollTarget> {
        if body.is_empty() || self.widths.is_empty() {
            return None;
        }
        let widths = self.visible_widths(body.width);
        let columns = self.first_column..self.first_column + widths.len();
        let focus = self.column - self.first_column;
        let visible_rows = usize::from(body.height.saturating_sub(1));
        let row = self.state.selected();
        let mut offset = self.state.offset();
        if let Some(row) = row.filter(|_| visible_rows > 0) {
            offset = offset.min(row).max((row + 1).saturating_sub(visible_rows));
            *self.state.offset_mut() = offset;
        }
        let header = headers[columns.clone()]
            .iter()
            .map(|name| single_line(name.as_ref()));
        let visible = rows.iter().skip(offset).take(visible_rows).map(|row| {
            Row::new(
                row.as_ref()[columns.clone()]
                    .iter()
                    .map(|cell| single_line(cell)),
            )
        });
        let table = Table::new(visible, widths.iter().copied().map(Constraint::Length))
            .header(Row::new(header).style(Style::new().add_modifier(Modifier::BOLD)))
            .row_highlight_style(GRID_AXIS_STYLE)
            .column_highlight_style(GRID_AXIS_STYLE)
            .cell_highlight_style(SELECTED_CELL_STYLE)
            .column_spacing(COLUMN_SPACING);
        let line = row
            .and_then(|row| row.checked_sub(offset))
            .filter(|line| *line < visible_rows);
        let mut viewport = TableState::new()
            .with_selected(line)
            .with_selected_column(focus);
        frame.render_stateful_widget(table, body, &mut viewport);

        let row = row?;
        let line = line? as u16;
        let cell_width = widths[focus];
        let value = Span::raw(single_line(&rows[row].as_ref()[self.column]));
        if value.width() <= usize::from(cell_width) {
            return None;
        }
        let target = (row, self.column, cell_width);
        if scroll_target == Some(target) && scroll_step > 0 {
            let x = body.x
                + widths[..focus]
                    .iter()
                    .map(|width| width + COLUMN_SPACING)
                    .sum::<u16>();
            let cell = Rect::new(x, body.y + 1 + line, cell_width, 1);
            render_scrolling_cell(frame, cell, &value, scroll_step, SELECTED_CELL_STYLE);
        }
        Some(target)
    }
}

fn column_width(value: &str) -> u16 {
    Span::raw(single_line(value))
        .width()
        .clamp(1, MAX_COLUMN_WIDTH) as u16
}
