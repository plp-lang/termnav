use std::{
    collections::{HashMap, HashSet},
    io,
    time::{Duration, Instant},
};

use caseless::default_case_fold_str;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame, Terminal,
    backend::Backend,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::Span,
    widgets::{Borders, Cell, Paragraph, Row, Table, TableState, Wrap},
};

use super::{
    COLUMN_SPACING, NAME_SCROLL_DELAY, NAME_SCROLL_INTERVAL, SELECTION_STYLE, back_key,
    backward_references, clipboard, count_key, data_block, data_title,
    exit_confirmation::{ExitConfirmation, KeyAction},
    export_dialog, filter, help, history, info, interrupted, lob_dialog, menu_border_type,
    move_selection, palette, pipe, refresh_key, render_footer, render_list_search,
    render_scrolling_cell, search_key, sums, view_title,
};
use crate::{
    names::single_line,
    view_records::{ReferenceFilter, ViewRecords, visible_columns},
};

const MAX_COLUMN_WIDTH: usize = 24;
const GRID_AXIS_STYLE: Style = Style::new().add_modifier(Modifier::BOLD);
const SELECTED_CELL_STYLE: Style =
    SELECTION_STYLE.add_modifier(Modifier::BOLD.union(Modifier::UNDERLINED));
const SELECTED_MARKED_CELL_STYLE: Style = SELECTED_CELL_STYLE.fg(Color::LightCyan);
const MARKED_STYLE: Style = Style::new().fg(Color::Black).bg(Color::Cyan);

pub(super) enum Action<'a> {
    Back,
    Quit,
    Refresh,
    Count,
    SumColumns {
        row: Option<usize>,
        columns: Vec<usize>,
    },
    ColumnStatistics {
        row: Option<usize>,
        column: usize,
    },
    LoadHistory(history::Request<'a>),
    LoadBackwardReferences(backward_references::Request<'a>),
    LoadExport(i64),
    LoadLob(Box<lob_dialog::Dialog>),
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
    selection: Selection,
    query: String,
    editing_search: bool,
    pending_export: Option<export_dialog::Dialog>,
    pub(super) pending_lob: Option<Box<lob_dialog::Dialog>>,
    save_status: Option<String>,
}

impl Position {
    pub(super) fn marked_rows(&self) -> &HashSet<usize> {
        &self.selection.rows
    }

    pub(super) fn reset_row(&mut self) {
        self.row = 0;
        self.offset = 0;
    }

    pub(super) fn records_replaced(&mut self, same_columns: bool) {
        self.selection.rows.clear();
        if !same_columns {
            self.selection.columns.clear();
        }
    }

    pub(super) fn finish_export(
        &mut self,
        records: &ViewRecords,
        result: Result<ViewRecords, String>,
    ) {
        if let Some(dialog) = &mut self.pending_export
            && let export_dialog::Action::Saved(path) = dialog.finish_load(records, result)
        {
            self.pending_export = None;
            self.save_status = Some(format!("Сохранено: {}", path.display()));
        }
    }

    pub(super) fn finish_lob(
        &mut self,
        mut dialog: Box<lob_dialog::Dialog>,
        result: Result<Vec<u8>, String>,
    ) {
        if let lob_dialog::Action::Saved(path) = dialog.finish_load(result) {
            self.save_status = Some(format!("Сохранено: {}", path.display()));
        } else {
            self.pending_lob = Some(dialog);
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Focus {
    #[default]
    Rows,
    Headers,
}

#[derive(Clone, Copy)]
enum MarkAction {
    Add,
    Remove,
}

#[derive(Default)]
struct Selection {
    focus: Focus,
    rows: HashSet<usize>,
    columns: Vec<usize>,
}

impl Selection {
    fn switch_focus(&mut self) {
        self.focus = match self.focus {
            Focus::Rows => Focus::Headers,
            Focus::Headers => Focus::Rows,
        };
    }

    fn start_marking(&mut self, index: usize) -> MarkAction {
        if self.unmark(index) {
            MarkAction::Remove
        } else {
            self.mark(index);
            MarkAction::Add
        }
    }

    fn focused_index(&self, grid: &Grid) -> Option<usize> {
        match self.focus {
            Focus::Rows => grid.selected_source_row(),
            Focus::Headers => Some(grid.column),
        }
    }

    fn copy_value<'a>(&self, records: &'a ViewRecords, grid: &Grid) -> Option<&'a str> {
        match self.focus {
            Focus::Rows => grid.selected_value(&records.rows),
            Focus::Headers => records.headers.get(grid.column).map(String::as_str),
        }
    }

    fn mark(&mut self, index: usize) {
        match self.focus {
            Focus::Rows => {
                self.rows.insert(index);
            }
            Focus::Headers if !self.columns.contains(&index) => self.columns.push(index),
            Focus::Headers => {}
        }
    }

    fn unmark(&mut self, index: usize) -> bool {
        match self.focus {
            Focus::Rows => self.rows.remove(&index),
            Focus::Headers => {
                let Some(position) = self.columns.iter().position(|&column| column == index) else {
                    return false;
                };
                self.columns.remove(position);
                true
            }
        }
    }

    fn clear_marks(&mut self) -> bool {
        let had_marks = !self.rows.is_empty() || !self.columns.is_empty();
        self.rows.clear();
        self.columns.clear();
        had_marks
    }
}

#[derive(Default)]
pub(super) struct Messages<'a> {
    pub(super) status: Option<&'a str>,
    pub(super) count: Option<&'a str>,
    pub(super) aggregate_error: Option<(&'a str, &'a str)>,
    pub(super) elapsed: Option<Duration>,
    pub(super) filtered: bool,
    pub(super) pipe: Option<&'a pipe::Pipes>,
}

fn record_commands(
    commands: &mut Vec<palette::Command>,
    grid: Option<&(&ViewRecords, Grid)>,
    position: &Position,
) {
    use palette::Command;

    if let Some((records, grid)) = grid {
        commands.extend([
            Command::letter("Открыть фильтр по колонкам", "f", 'f'),
            Command::letter("Экспортировать записи", "e", 'e'),
            Command::letter("Подсчитать записи", "n", 'n'),
            Command::letter("Начать поиск по записям", "/", '/'),
        ]);
        let row = grid
            .selected_source_row()
            .and_then(|index| records.rows.get(index));
        let column = visible_columns(&records.columns).nth(grid.column);
        if !records.columns.is_empty() || row.is_some() {
            commands.push(Command::letter("Открыть инспектор колонок", "i", 'i'));
        }
        if backward_references::Request::new(row).is_ok() {
            commands.push(Command::letter("Показать обратные ссылки", "b", 'b'));
        }
        if history::Kind::States.request(row, column).is_ok() {
            commands.push(Command::letter(
                "Показать историю состояний записи",
                "s",
                's',
            ));
        }
        if history::Kind::Values.request(row, column).is_ok() {
            commands.push(Command::letter(
                "Показать историю значения ячейки",
                "v",
                'v',
            ));
        }
        if row.is_some()
            && position.selection.focus == Focus::Rows
            && records.headers.get(grid.column).is_some()
        {
            commands.push(Command::key(
                "Открыть значение, ссылку, коллекцию или файл",
                "enter",
                KeyCode::Enter,
            ));
        }
        if !grid.widths.is_empty() {
            commands.push(Command::letter(sums::TITLE, "g", 'g'));
            commands.push(Command::letter(sums::STATISTICS_TITLE, "t", 't'));
            commands.push(Command::key(
                "Переключиться между строками и колонками",
                "tab",
                KeyCode::Tab,
            ));
            if position.selection.focused_index(grid).is_some() {
                commands.push(Command::key(
                    "Начать или закончить выделение диапазона",
                    "space",
                    KeyCode::Char(' '),
                ));
            }
        }
    }
    commands.push(Command::letter("Обновить таблицу записей", "r", 'r'));
    let back = if !position.query.is_empty() {
        "Сбросить поиск"
    } else if !position.selection.rows.is_empty() || !position.selection.columns.is_empty() {
        "Снять отметки"
    } else {
        "Вернуться назад"
    };
    commands.push(Command::key(back, "esc", KeyCode::Esc));
}

pub(super) fn browse<'a, B: Backend>(
    terminal: &mut Terminal<B>,
    view_names: [&str; 2],
    records: Result<&'a ViewRecords, &str>,
    messages: Messages<'_>,
    position: &mut Position,
    connection: &str,
    mut read_event: impl FnMut(Option<Duration>) -> io::Result<Option<Event>>,
) -> io::Result<Action<'a>>
where
    B::Error: Send + Sync + 'static,
{
    let received_rows = records.map_or(0, |records| records.rows.len());
    let mut grid = records.map(|records| {
        let mut grid = Grid::new(&records.headers, &records.rows, position);
        if !position.query.is_empty() {
            grid.apply_search(
                &records.rows,
                &position.query,
                position.row,
                position.offset,
            );
        }
        (records, grid)
    });
    let mut popup = messages
        .aggregate_error
        .map(|(title, error)| help::Popup::value(title, error))
        .or_else(|| messages.count.map(help::Popup::count));
    let mut guide: Option<help::Guide> = None;
    let mut palette = palette::Palette::default();
    let mut details: Option<info::Table> = None;
    let mut export = position.pending_export.take();
    let mut lob = position.pending_lob.take();
    let mut exit = ExitConfirmation::default();
    let mut marking = None;
    let mut save_status = position.save_status.take();
    let mut copy_status = None;
    let mut scroll_target = None;
    let mut scroll_step = 0;
    let mut scroll_deadline = Instant::now();
    loop {
        let mut next_target = None;
        terminal
            .draw(|frame| {
                let height = frame.area().height;
                let modal = palette.is_open()
                    || guide.is_some()
                    || popup.is_some()
                    || export.is_some()
                    || lob.is_some()
                    || exit.is_open();
                let show_search = grid.is_ok() && details.is_none();
                let search_focused = show_search && position.editing_search && !modal;
                let status = if marking.is_none() && grid.is_ok() && details.is_none() {
                    save_status.as_deref().or(messages.status)
                } else {
                    None
                };
                let search_height = match height {
                    9.. if show_search => 3,
                    2 if status.is_some() && !search_focused => 0,
                    2.. if show_search => 1,
                    _ => u16::from(search_focused),
                };
                let footer_height = u16::from(height > search_height);
                let status_height =
                    u16::from(status.is_some() && height > search_height + footer_height);
                let [table_area, search_area, status_area, footer] = Layout::vertical([
                    Constraint::Fill(1),
                    Constraint::Length(search_height),
                    Constraint::Length(status_height),
                    Constraint::Length(footer_height),
                ])
                .areas(frame.area());
                let has_grid = details.is_some()
                    || grid.as_ref().is_ok_and(|(_, grid)| !grid.widths.is_empty());
                let border_type = menu_border_type(!modal && !search_focused);
                let (mut block, borders) =
                    data_block(table_area, 1 + u16::from(has_grid), border_type);
                let marking_label = marking.map(|action| match action {
                    MarkAction::Add => "Выделение включено",
                    MarkAction::Remove => "Снятие выделения",
                });
                if borders.contains(Borders::TOP) {
                    let screen = if details.is_some() {
                        "Инспектор колонок"
                    } else {
                        "Записи"
                    };
                    let title = view_title(screen, view_names, border_type);
                    block = data_title(
                        block,
                        title,
                        table_area.width,
                        received_rows,
                        messages.elapsed,
                    );
                }
                let body = block.inner(table_area);
                frame.render_widget(block, table_area);
                let empty_message = |default| {
                    if position.query.is_empty() {
                        default
                    } else {
                        "Ничего не найдено"
                    }
                };
                match (&mut details, &mut grid) {
                    (Some(table), _) => {
                        next_target = table.render(frame, body, scroll_target, scroll_step);
                    }
                    (_, Ok((_, grid))) if grid.widths.is_empty() => {
                        frame.render_widget(Paragraph::new(empty_message("Нет колонок")), body);
                    }
                    (_, Ok((records, grid))) => {
                        let (offset, first_column) = (grid.state.offset(), grid.first_column);
                        next_target = grid.render_with_selection(
                            frame,
                            body,
                            &records.headers,
                            &records.rows,
                            (scroll_target, scroll_step),
                            Some(&position.selection),
                        );
                        if modal {
                            *grid.state.offset_mut() = offset;
                            grid.first_column = first_column;
                        }
                        if grid.row_count(records.rows.len()) == 0 {
                            frame.render_widget(
                                Paragraph::new(empty_message("Нет записей")),
                                Rect {
                                    y: body.y.saturating_add(1),
                                    height: body.height.saturating_sub(1),
                                    ..body
                                },
                            );
                        }
                    }
                    (_, Err(message)) => {
                        frame.render_widget(
                            Paragraph::new(*message).wrap(Wrap { trim: true }),
                            body,
                        );
                    }
                }
                if show_search {
                    render_list_search(frame, search_area, &position.query, search_focused);
                }
                if let Some(status) = status {
                    frame.render_widget(Paragraph::new(single_line(status)), status_area);
                }
                let footer_status = if details.is_none() {
                    marking_label.or(messages.filtered.then_some("Фильтр активен"))
                } else {
                    None
                };
                render_footer(
                    frame,
                    footer,
                    connection,
                    copy_status.as_deref().or(footer_status),
                );
                let mut popup_area = frame.area();
                popup_area.height = popup_area.height.saturating_sub(footer.height);
                if let Some(popup) = &mut popup {
                    popup.render(frame, popup_area);
                }
                if !exit.is_open()
                    && let Some(dialog) = &export
                {
                    dialog.render(frame, popup_area);
                }
                if !exit.is_open()
                    && let Some(dialog) = &mut lob
                {
                    dialog.render(frame, popup_area);
                }
                exit.render(
                    frame,
                    if popup_area.is_empty() {
                        frame.area()
                    } else {
                        popup_area
                    },
                );
                if let Some(guide) = &mut guide {
                    guide.render(frame, popup_area);
                }
                palette.render(frame, frame.area());
            })
            .map_err(io::Error::other)?;

        if next_target != scroll_target {
            scroll_target = next_target;
            scroll_step = 0;
            scroll_deadline = Instant::now() + NAME_SCROLL_DELAY;
        }
        let timeout = scroll_target
            .filter(|_| {
                !palette.is_open()
                    && guide.is_none()
                    && popup.is_none()
                    && export.is_none()
                    && lob.is_none()
                    && !exit.is_open()
            })
            .map(|_| scroll_deadline.saturating_duration_since(Instant::now()));
        let Some(input) = read_event(timeout)? else {
            scroll_step += 1;
            scroll_deadline = Instant::now() + NAME_SCROLL_INTERVAL;
            continue;
        };
        let Event::Key(key) = input else {
            match input {
                Event::Resize(..) => scroll_target = None,
                Event::Paste(text) => {
                    palette.paste(&text);
                }
                Event::FocusLost => marking = None,
                _ => {}
            }
            continue;
        };
        if key.kind == KeyEventKind::Release {
            continue;
        }
        if key.kind == KeyEventKind::Repeat && key.code == KeyCode::Esc {
            continue;
        }
        let section = if exit.is_open() {
            None
        } else if guide.is_some() {
            Some(help::Section::Help)
        } else if let Some(window) = &popup {
            Some(window.section())
        } else if let Some(dialog) = &export {
            dialog.help_section()
        } else if let Some(dialog) = &lob {
            dialog.help_section()
        } else if details.is_some() {
            Some(help::Section::RecordInfo)
        } else {
            (!position.editing_search).then_some(help::Section::Records)
        };
        let Some(palette::Action::Key(key)) =
            palette.route(key, section, messages.pipe.is_some(), |commands| {
                if section == Some(help::Section::Records) {
                    record_commands(commands, grid.as_ref().ok(), position);
                }
            })
        else {
            continue;
        };
        if section.is_some()
            && pipe::show_if_requested(messages.pipe, key, terminal, connection, &mut read_event)?
        {
            scroll_deadline = Instant::now() + NAME_SCROLL_INTERVAL;
            continue;
        }
        if help::route(&mut guide, key, section) {
            marking = None;
            scroll_deadline = Instant::now() + NAME_SCROLL_INTERVAL;
            continue;
        }
        match exit.handle_key(key, false) {
            KeyAction::Quit => return Ok(Action::Quit),
            KeyAction::Interrupt => return Err(interrupted()),
            KeyAction::Handled => {
                marking = None;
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
                export_dialog::Action::Load(limit) => {
                    if let Ok((_, grid)) = &grid {
                        grid.save_position(position);
                    }
                    position.pending_export = export.take();
                    return Ok(Action::LoadExport(limit));
                }
                export_dialog::Action::Saved(path) => {
                    save_status = Some(format!("Сохранено: {}", path.display()));
                }
                export_dialog::Action::Cancel => {}
            }
            export = None;
            scroll_deadline = Instant::now() + NAME_SCROLL_INTERVAL;
            continue;
        }
        if let Some(mut dialog) = lob.take() {
            match dialog.handle_key(key) {
                lob_dialog::Action::Continue => lob = Some(dialog),
                lob_dialog::Action::Close => {}
                lob_dialog::Action::Load => {
                    if let Ok((_, grid)) = &grid {
                        grid.save_position(position);
                    }
                    return Ok(Action::LoadLob(dialog));
                }
                lob_dialog::Action::Saved(path) => {
                    save_status = Some(format!("Сохранено: {}", path.display()));
                }
            }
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
        if clipboard::opens(key)
            && matches!(
                section,
                Some(help::Section::Records | help::Section::RecordInfo)
            )
        {
            let value = if let Some(table) = &details {
                table.selected_value()
            } else {
                grid.as_ref()
                    .ok()
                    .and_then(|(records, grid)| position.selection.copy_value(records, grid))
            };
            copy_status = clipboard::copy(value);
            continue;
        }
        copy_status = None;
        if let Some(current) = &mut details {
            if back_key(key) || info::opens(key) {
                details = None;
                scroll_target = None;
            } else {
                current.move_selection(key.code);
            }
            continue;
        }
        if let Ok((records, grid)) = &mut grid {
            let query_changed = match (key.code, key.modifiers) {
                _ if !position.editing_search && search_key(key) => {
                    position.editing_search = true;
                    marking = None;
                    continue;
                }
                (KeyCode::Esc, _) if position.editing_search || !position.query.is_empty() => {
                    position.editing_search = false;
                    if position.query.is_empty() {
                        continue;
                    }
                    position.query.clear();
                    true
                }
                (KeyCode::Enter, _) if position.editing_search => {
                    if key.kind == KeyEventKind::Press {
                        position.editing_search = false;
                    }
                    continue;
                }
                (KeyCode::Backspace, _) if position.editing_search => {
                    position.query.pop().is_some()
                }
                (KeyCode::Char(ch), KeyModifiers::NONE | KeyModifiers::SHIFT)
                    if position.editing_search && !ch.is_control() =>
                {
                    position.query.push(ch);
                    true
                }
                _ => false,
            };
            if query_changed {
                grid.apply_search(&records.rows, &position.query, 0, 0);
                marking = None;
                scroll_target = None;
                continue;
            }
            if position.editing_search
                && !matches!(
                    key.code,
                    KeyCode::Up | KeyCode::Down | KeyCode::Left | KeyCode::Right
                )
            {
                continue;
            }
        }
        if info::opens(key)
            && let Ok((records, grid)) = &grid
            && (!records.columns.is_empty() || grid.state.selected().is_some())
        {
            let items = grid
                .selected_source_row()
                .map(|row| records.rows[row].items.as_slice())
                .unwrap_or_default();
            details = Some(info::record(&records.columns, items)?);
            marking = None;
            scroll_target = None;
            continue;
        }
        if records.is_ok() && export_dialog::Dialog::opens(key) {
            marking = None;
            let [short_name, _] = view_names;
            export = Some(export_dialog::Dialog::new(
                short_name,
                received_rows,
                position.selection.rows.clone(),
                position.selection.columns.clone(),
            ));
            save_status = None;
            continue;
        }
        if backward_references::opens(key)
            && let Ok((records, grid)) = &grid
        {
            let row = grid
                .selected_source_row()
                .and_then(|row| records.rows.get(row));
            match backward_references::Request::new(row) {
                Ok(request) => {
                    grid.save_position(position);
                    return Ok(Action::LoadBackwardReferences(request));
                }
                Err(message) => {
                    marking = None;
                    popup = Some(help::Popup::value(backward_references::TITLE, message));
                }
            }
            continue;
        }
        if let Some(kind) = history::Kind::from_key(key)
            && let Ok((records, grid)) = &grid
        {
            let row = grid
                .selected_source_row()
                .and_then(|row| records.rows.get(row));
            let column = visible_columns(&records.columns).nth(grid.column);
            match kind.request(row, column) {
                Ok(request) => {
                    grid.save_position(position);
                    return Ok(Action::LoadHistory(request));
                }
                Err(message) => {
                    marking = None;
                    popup = Some(help::Popup::value("История", message));
                }
            }
            continue;
        }
        match key.code {
            _ if filter::opens(key)
                && let Ok((_, grid)) = &grid =>
            {
                grid.save_position(position);
                return Ok(Action::Filter {
                    row: grid.selected_source_row(),
                    column: grid.column,
                });
            }
            _ if count_key(key)
                && let Ok((_, grid)) = &grid =>
            {
                grid.save_position(position);
                return Ok(Action::Count);
            }
            _ if sum_columns_key(key)
                && let Ok((_, grid)) = &grid
                && !grid.widths.is_empty() =>
            {
                grid.save_position(position);
                let columns = &position.selection.columns;
                return Ok(Action::SumColumns {
                    row: grid.selected_source_row(),
                    columns: if columns.is_empty() {
                        vec![grid.column]
                    } else {
                        columns.clone()
                    },
                });
            }
            _ if key.kind == KeyEventKind::Press
                && matches!(key.code, KeyCode::Char('t' | 'T' | 'е' | 'Е'))
                && matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT)
                && let Ok((_, grid)) = &grid
                && !grid.widths.is_empty() =>
            {
                grid.save_position(position);
                return Ok(Action::ColumnStatistics {
                    row: grid.selected_source_row(),
                    column: grid.column,
                });
            }
            KeyCode::Enter
                if key.kind == KeyEventKind::Press
                    && key.modifiers == KeyModifiers::NONE
                    && position.selection.focus == Focus::Rows
                    && let Ok((records, grid)) = &grid
                    && let Some(row) = grid.selected_source_row() =>
            {
                if let Some(column) = visible_columns(&records.columns).nth(grid.column)
                    && let Some(kind) = lob_dialog::Kind::of_column(column)
                {
                    marking = None;
                    save_status = None;
                    match lob_dialog::Dialog::new(kind, column, &records.rows[row]) {
                        Ok(dialog) => lob = Some(Box::new(dialog)),
                        Err(message) => popup = Some(help::Popup::value(&column.name, message)),
                    }
                    continue;
                }
                if let Some((class_id, filter)) = records.reference_at(row, grid.column) {
                    grid.save_position(position);
                    return Ok(Action::OpenReference { class_id, filter });
                }
                if let Some((title, value)) = records
                    .headers
                    .get(grid.column)
                    .zip(records.rows[row].cells.get(grid.column))
                {
                    marking = None;
                    popup = Some(help::Popup::value(title, value));
                }
            }
            _ if back_key(key) => {
                if !position.selection.clear_marks() {
                    return Ok(Action::Back);
                }
                marking = None;
            }
            _ if refresh_key(key) => {
                if let Ok((_, grid)) = &grid {
                    grid.save_position(position);
                }
                return Ok(Action::Refresh);
            }
            code if key.modifiers == KeyModifiers::NONE => {
                if let Ok((records, grid)) = &mut grid {
                    let selection = &mut position.selection;
                    match code {
                        KeyCode::Tab if key.kind == KeyEventKind::Press => {
                            marking = None;
                            selection.switch_focus();
                        }
                        KeyCode::Char(' ')
                            if key.kind == KeyEventKind::Press
                                && !grid.widths.is_empty()
                                && let Some(index) = selection.focused_index(grid) =>
                        {
                            if marking.take().is_none() {
                                marking = Some(selection.start_marking(index));
                            }
                        }
                        KeyCode::Up | KeyCode::Down | KeyCode::Left | KeyCode::Right
                            if !grid.widths.is_empty()
                                && (selection.focus == Focus::Rows
                                    || matches!(code, KeyCode::Left | KeyCode::Right)) =>
                        {
                            let previous = selection.focused_index(grid);
                            grid.move_selection(code, grid.row_count(records.rows.len()));
                            if let Some(index) = selection.focused_index(grid)
                                && Some(index) != previous
                            {
                                match marking {
                                    Some(MarkAction::Add) => selection.mark(index),
                                    Some(MarkAction::Remove) => {
                                        selection.unmark(index);
                                    }
                                    None => {}
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
}

fn sum_columns_key(key: KeyEvent) -> bool {
    key.kind == KeyEventKind::Press
        && matches!(key.code, KeyCode::Char('g' | 'G' | 'п' | 'П'))
        && matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT)
}

pub(super) type ScrollTarget = (usize, usize, u16);

pub(super) struct Grid {
    widths: Vec<u16>,
    pub(super) state: TableState,
    first_column: usize,
    pub(super) column: usize,
    matching_rows: Option<Vec<usize>>,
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
            matching_rows: None,
        }
    }

    pub(super) fn apply_search(
        &mut self,
        rows: &[impl AsRef<[String]>],
        query: &str,
        row: usize,
        offset: usize,
    ) {
        self.matching_rows = (!query.is_empty()).then(|| {
            let query = default_case_fold_str(query);
            rows.iter()
                .enumerate()
                .filter(|(_, record)| {
                    record
                        .as_ref()
                        .iter()
                        .any(|cell| default_case_fold_str(&single_line(cell)).contains(&query))
                })
                .map(|(index, _)| index)
                .collect()
        });
        let count = self.row_count(rows.len());
        let row = row.min(count.saturating_sub(1));
        self.state = TableState::new()
            .with_selected((count > 0).then_some(row))
            .with_offset(offset.min(row));
    }

    pub(super) fn row_count(&self, source_count: usize) -> usize {
        self.matching_rows.as_ref().map_or(source_count, Vec::len)
    }

    fn source_row(&self, index: usize) -> usize {
        self.matching_rows
            .as_ref()
            .map_or(index, |rows| rows[index])
    }

    pub(super) fn selected_source_row(&self) -> Option<usize> {
        self.state.selected().map(|index| self.source_row(index))
    }

    pub(super) fn selected_value<'a>(&self, rows: &'a [impl AsRef<[String]>]) -> Option<&'a str> {
        let row = rows.get(self.selected_source_row()?)?;
        row.as_ref().get(self.column).map(String::as_str)
    }

    pub(super) fn position(&self) -> Position {
        let mut position = Position::default();
        self.save_position(&mut position);
        position
    }

    fn save_position(&self, position: &mut Position) {
        position.row = self.state.selected().unwrap_or_default();
        position.offset = self.state.offset();
        position.column = self.column;
        position.first_column = self.first_column;
    }

    pub(super) fn scale_column_width(&mut self, column: usize, factor: u16) {
        self.widths[column] = self.widths[column].saturating_mul(factor);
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

    fn visible_widths(
        &mut self,
        width: u16,
        numbered_headers: &HashMap<usize, String>,
    ) -> Vec<u16> {
        let column_width_at = |index: usize| {
            let base = self.widths[index];
            numbered_headers
                .get(&index)
                .map_or(base, |header| base.max(column_width(header)))
                .min(width)
        };
        self.first_column = self.first_column.min(self.column);
        let mut remaining = width;
        // Make room for the focused column and as many preceding columns as fit.
        for index in (self.first_column..=self.column).rev() {
            let column_width = column_width_at(index);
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
        for index in self.first_column..self.widths.len() {
            let column_width = column_width_at(index);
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
        self.render_with_selection(
            frame,
            body,
            headers,
            rows,
            (scroll_target, scroll_step),
            None,
        )
    }

    fn render_with_selection(
        &mut self,
        frame: &mut Frame<'_>,
        body: Rect,
        headers: &[impl AsRef<str>],
        rows: &[impl AsRef<[String]>],
        (scroll_target, scroll_step): (Option<ScrollTarget>, usize),
        selection: Option<&Selection>,
    ) -> Option<ScrollTarget> {
        if body.is_empty() || self.widths.is_empty() {
            return None;
        }
        let numbered_headers: HashMap<_, _> = selection
            .into_iter()
            .flat_map(|selection| selection.columns.iter().enumerate())
            .filter_map(|(index, &column)| {
                let name = single_line(headers.get(column)?.as_ref());
                Some((column, format!("[{}] {name}", index + 1)))
            })
            .collect();
        let header_focus = selection.is_some_and(|selection| selection.focus == Focus::Headers);
        let widths = self.visible_widths(body.width, &numbered_headers);
        let columns = self.first_column..self.first_column + widths.len();
        let focus = self.column - self.first_column;
        let visible_rows = usize::from(body.height.saturating_sub(1));
        let row = self.state.selected();
        let mut offset = self.state.offset();
        if let Some(row) = row.filter(|_| visible_rows > 0) {
            offset = offset.min(row).max((row + 1).saturating_sub(visible_rows));
            *self.state.offset_mut() = offset;
        }
        let row_is_marked = |index| {
            selection.is_some_and(|selection| selection.rows.contains(&self.source_row(index)))
        };
        let row_style = |index| {
            if row_is_marked(index) {
                MARKED_STYLE
            } else {
                Style::default()
            }
        };
        let focused_cell_style = if row.is_some_and(row_is_marked) {
            SELECTED_MARKED_CELL_STYLE
        } else {
            SELECTED_CELL_STYLE
        };
        let header = columns.clone().map(|index| {
            let focused = header_focus && index == self.column;
            let (text, style) = match (numbered_headers.get(&index), focused) {
                (Some(label), true) => (label.as_str().into(), SELECTED_MARKED_CELL_STYLE),
                (Some(label), false) => (label.as_str().into(), MARKED_STYLE),
                (None, true) => (single_line(headers[index].as_ref()), SELECTED_CELL_STYLE),
                (None, false) => (single_line(headers[index].as_ref()), Style::default()),
            };
            Cell::new(text).style(style)
        });
        let visible = (offset..self.row_count(rows.len()))
            .take(visible_rows)
            .map(|index| {
                let row = &rows[self.source_row(index)];
                Row::new(
                    row.as_ref()[columns.clone()]
                        .iter()
                        .map(|cell| single_line(cell)),
                )
                .style(row_style(index))
            });
        let table = Table::new(visible, widths.iter().copied().map(Constraint::Length))
            .header(Row::new(header).style(Style::new().add_modifier(Modifier::BOLD)))
            .row_highlight_style(GRID_AXIS_STYLE)
            .column_highlight_style(GRID_AXIS_STYLE)
            .cell_highlight_style(focused_cell_style)
            .column_spacing(COLUMN_SPACING);
        let line = row
            .and_then(|row| row.checked_sub(offset))
            .filter(|line| *line < visible_rows);
        let mut viewport = TableState::new();
        if !header_focus {
            viewport = viewport.with_selected(line).with_selected_column(focus);
        }
        frame.render_stateful_widget(table, body, &mut viewport);

        if header_focus {
            return None;
        }
        let row = row?;
        let line = line? as u16;
        let cell_width = widths[focus];
        let value = Span::raw(single_line(
            &rows[self.source_row(row)].as_ref()[self.column],
        ));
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
            render_scrolling_cell(frame, cell, &value, scroll_step, focused_cell_style);
        }
        Some(target)
    }
}

fn column_width(value: &str) -> u16 {
    Span::raw(single_line(value))
        .width()
        .clamp(1, MAX_COLUMN_WIDTH) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_uses_the_focused_header_when_no_rows_are_selected() {
        let records = ViewRecords {
            headers: vec!["Code".into(), "Description".into()],
            rows: Vec::new(),
            columns: Vec::new(),
        };
        let mut grid = Grid::new(&records.headers, &records.rows, &Position::default());
        grid.move_selection(KeyCode::Right, 0);
        let mut selection = Selection::default();
        assert_eq!(selection.copy_value(&records, &grid), None);
        selection.switch_focus();
        assert_eq!(selection.copy_value(&records, &grid), Some("Description"));
    }
}
