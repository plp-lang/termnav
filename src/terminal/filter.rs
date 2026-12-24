use std::{
    io,
    time::{Duration, Instant},
};

use as2mca_api::responses::ColumnBase;
use crossterm::{
    event::{
        DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEvent, KeyEventKind,
        KeyModifiers,
    },
    execute,
};
use ratatui::{
    Frame, Terminal,
    backend::Backend,
    layout::{Constraint, Layout, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{Borders, Clear, Paragraph},
};

use super::{
    NAME_SCROLL_DELAY, NAME_SCROLL_INTERVAL, SELECTION_STYLE, back_key, clipboard, data_block,
    exit_confirmation::{ExitConfirmation, KeyAction},
    filter_command, help, interrupted, menu_border_type, palette, pipe, popup_block,
    records::{Grid, Position, ScrollTarget},
    render_footer, view_title,
};
use crate::{
    names::single_line,
    view_filter::{
        ColumnFilter, ColumnFilters, Condition, InvalidCondition, Operator, ViewFilterDraft,
        supports_case_sensitivity,
    },
    view_records::{ReferenceFilter, RequestFilters, SYSTEM_COLUMNS},
};

mod sql_text;
use sql_text::SqlText;

const NAME: usize = 1;
const CASE_SENSITIVE: usize = 3;
const COMPARISON: usize = 4;
const FIRST_VALUE: usize = 5;

pub(super) struct BracketedPaste(bool);

impl BracketedPaste {
    pub(super) fn enable(interactive: bool) -> Self {
        Self(interactive && execute!(io::stderr(), EnableBracketedPaste).is_ok())
    }
}

impl Drop for BracketedPaste {
    fn drop(&mut self) {
        if self.0 {
            let _ = execute!(io::stderr(), DisableBracketedPaste);
        }
    }
}

pub(super) enum Action {
    Cancel,
    Apply(ViewFilterDraft, Option<RequestFilters>),
}

pub(super) struct Source<'a> {
    pub(super) target: filter_command::Target<'a>,
    pub(super) names: [&'a str; 2],
    pub(super) columns: &'a [(String, ColumnBase)],
    pub(super) connection: &'a str,
    pub(super) default_hint: &'a str,
    pub(super) error: Option<&'a str>,
    pub(super) pipe: Option<&'a pipe::Pipes>,
}

pub(super) fn opens(key: KeyEvent) -> bool {
    letter_shortcut(key) && matches!(key.code, KeyCode::Char('f' | 'F' | 'а' | 'А'))
}

pub(super) fn reset_column_filters(
    draft: &ViewFilterDraft,
    old_count: usize,
    new_count: usize,
) -> ViewFilterDraft {
    let mut reset = draft.clone();
    reset.columns = ColumnFilters::new(new_count);
    reset
        .columns
        .0
        .extend(draft.columns.0.iter().skip(old_count).cloned());
    reset
}

fn letter_shortcut(key: KeyEvent) -> bool {
    key.kind == KeyEventKind::Press
        && matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT)
}

fn is_add_key(code: KeyCode) -> bool {
    matches!(code, KeyCode::Char('a' | 'A' | 'ф' | 'Ф'))
}

fn commands_key(key: KeyEvent) -> bool {
    letter_shortcut(key) && matches!(key.code, KeyCode::Char('e' | 'E' | 'у' | 'У'))
}

pub(super) fn edit<B: Backend>(
    terminal: &mut Terminal<B>,
    source: Source<'_>,
    draft: ViewFilterDraft,
    row: usize,
    seed: Option<Condition>,
    read_event: &mut impl FnMut(Option<Duration>) -> io::Result<Option<Event>>,
) -> io::Result<Action>
where
    B::Error: Send + Sync + 'static,
{
    let system = SystemRows {
        id_row: source.columns.len(),
        fixed_id: source
            .target
            .reference
            .and_then(|reference| reference.object_id),
    };
    let mut columns = source.columns.to_vec();
    columns.extend([
        (SYSTEM_COLUMNS[0].into(), ColumnBase::Number),
        (SYSTEM_COLUMNS[1].into(), ColumnBase::String),
    ]);
    let mut editor = Editor::new(&columns, draft.columns, row, seed).with_system_rows(system);
    editor.extra_filter.value = draft.extra_filter;
    editor.default_hint = source.default_hint;
    editor.hint.value = if draft.hint.trim().is_empty() {
        source.default_hint.to_owned()
    } else {
        draft.hint
    };
    editor.error = source.error;
    let bases: Vec<_> = source.columns.iter().map(|(_, base)| base).collect();
    let mut exit = ExitConfirmation::default();
    let mut popup: Option<help::Popup<'_>> = None;
    let mut guide: Option<help::Guide> = None;
    let mut palette = palette::Palette::default();
    let mut scroll_target = None;
    let mut scroll_step = 0;
    let mut scroll_deadline = Instant::now();
    loop {
        let mut next_target = None;
        terminal
            .draw(|frame| {
                let focused =
                    !palette.is_open() && guide.is_none() && popup.is_none() && !exit.is_open();
                next_target = editor.render(frame, &source, scroll_target, scroll_step, focused);
                let popup_area = popup_area(frame.area());
                if let Some(popup) = &mut popup {
                    popup.render(frame, popup_area);
                }
                exit.render(frame, popup_area);
                if let Some(guide) = &mut guide {
                    guide.render(frame, popup_area);
                }
                palette.render(frame, frame.area());
            })
            .map_err(io::Error::other)?;
        let next_target = next_target.filter(|_| {
            !palette.is_open() && guide.is_none() && popup.is_none() && !exit.is_open()
        });
        if next_target != scroll_target {
            scroll_target = next_target;
            scroll_step = 0;
            scroll_deadline = Instant::now() + NAME_SCROLL_DELAY;
        }
        let timeout =
            scroll_target.map(|_| scroll_deadline.saturating_duration_since(Instant::now()));
        let Some(event) = read_event(timeout)? else {
            scroll_step += 1;
            scroll_deadline = Instant::now() + NAME_SCROLL_INTERVAL;
            continue;
        };
        let Event::Key(key) = event else {
            if matches!(event, Event::Resize(..)) {
                scroll_target = None;
            }
            if let Event::Paste(text) = event
                && !palette.paste(&text)
                && guide.is_none()
                && popup.is_none()
                && !exit.is_open()
            {
                editor.paste(&text);
            }
            continue;
        };
        if key.kind == KeyEventKind::Release {
            continue;
        }
        let section = if exit.is_open() {
            None
        } else if guide.is_some() {
            Some(help::Section::Help)
        } else if let Some(window) = &popup {
            Some(window.section())
        } else {
            match (&editor.panel, &editor.mode) {
                (Panel::Columns, Mode::Navigate) => Some(help::Section::Filter),
                (Panel::Columns, Mode::Menu { .. }) => Some(help::Section::Menu),
                _ => None,
            }
        };
        let key = match palette.route(key, section, source.pipe.is_some(), |commands| {
            if section == Some(help::Section::Filter) {
                editor.palette_commands(commands, source.target);
            }
        }) {
            Some(palette::Action::Key(key)) => key,
            Some(palette::Action::ClearColumn) => {
                editor.clear_column();
                continue;
            }
            _ => continue,
        };
        if section.is_some()
            && pipe::show_if_requested(source.pipe, key, terminal, source.connection, read_event)?
        {
            scroll_deadline = Instant::now() + NAME_SCROLL_INTERVAL;
            continue;
        }
        if help::route(&mut guide, key, section) {
            continue;
        }
        match exit.handle_key(key, false) {
            KeyAction::Interrupt | KeyAction::Quit => return Err(interrupted()),
            KeyAction::Handled => continue,
            KeyAction::Pass => {}
        }
        if let Some(window) = &mut popup {
            if window.handle_key(key) {
                popup = None;
            }
            continue;
        }
        if back_key(key) && (key.code == KeyCode::Esc || !editor.is_text()) {
            if key.code == KeyCode::Esc
                && (!matches!(editor.panel, Panel::Columns)
                    || !matches!(editor.mode, Mode::Navigate))
            {
                editor.panel = Panel::Columns;
                editor.mode = Mode::Navigate;
                continue;
            }
            return Ok(Action::Cancel);
        }
        let navigating =
            matches!(editor.panel, Panel::Columns) && matches!(editor.mode, Mode::Navigate);
        if navigating && clipboard::opens(key) {
            editor.copy_status = clipboard::copy(
                editor
                    .columns
                    .get(editor.row)
                    .and_then(|(name, base)| {
                        editor
                            .row_cells(editor.row, name, base)
                            .into_iter()
                            .nth(editor.cell)
                    })
                    .as_deref(),
            );
            continue;
        }
        editor.copy_status = None;
        if navigating && (opens(key) || commands_key(key)) {
            if commands_key(key) && source.target.ambiguous {
                editor.error = Some("Короткое имя представления неоднозначно");
                continue;
            }
            let mut draft = ViewFilterDraft {
                columns: editor.draft.clone(),
                extra_filter: editor.extra_filter.value.clone(),
                hint: if editor.hint.value == editor.default_hint {
                    String::new()
                } else {
                    editor.hint.value.clone()
                },
            };
            for filter in &mut draft.columns.0 {
                let conditions = &mut filter.conditions;
                if !conditions[0].operator.needs_value() {
                    conditions.truncate(1);
                    conditions[0].value.clear();
                }
            }
            match system.to_request(&draft, &bases) {
                Ok(request) => {
                    for filter in &mut draft.columns.0 {
                        filter.conditions.retain(Condition::is_active);
                    }
                    if opens(key) {
                        return Ok(Action::Apply(draft, request));
                    }
                    let mut target = source.target;
                    if target
                        .reference
                        .is_some_and(|reference| reference.referencing.is_some())
                    {
                        editor.error = Some("Команды недоступны для фильтра обратных ссылок");
                        continue;
                    }
                    if let Some(request) = request {
                        if !request.class_ids.is_empty() {
                            editor.error = Some("Команды недоступны для фильтра CLASS_ID");
                            continue;
                        }
                        if let Some(object_id) = request.object_id {
                            target.reference = Some(ReferenceFilter {
                                object_id: Some(object_id),
                                collection_id: target
                                    .reference
                                    .and_then(|reference| reference.collection_id),
                                ..Default::default()
                            });
                        }
                    }
                    draft.columns.0.truncate(system.id_row);
                    popup = Some(help::Popup::commands(target.commands(&draft)));
                }
                Err(error) => {
                    editor.row = error.column;
                    editor.cell = FIRST_VALUE + error.condition;
                    editor.error = Some(error.message);
                }
            }
        } else if navigating
            && editor.cell == NAME
            && key.code == KeyCode::Enter
            && letter_shortcut(key)
            && let Some((name, _)) = columns.get(editor.row)
        {
            popup = Some(help::Popup::value("Имя колонки", name));
        } else {
            editor.handle_key(key);
        }
    }
}

#[derive(Clone, Copy)]
struct SystemRows {
    id_row: usize,
    fixed_id: Option<i64>,
}

impl SystemRows {
    fn to_request(
        self,
        draft: &ViewFilterDraft,
        bases: &[&ColumnBase],
    ) -> Result<Option<RequestFilters>, InvalidCondition> {
        let user_filter = draft.user_filter(bases)?;
        let columns = &draft.columns.0;
        let id = columns[self.id_row].conditions[0].value.trim();
        let object_id = if self.fixed_id.is_none() && !id.is_empty() {
            Some(id.parse().map_err(|_| InvalidCondition {
                column: self.id_row,
                condition: 0,
                message: "Введите целое число для ID",
            })?)
        } else {
            None
        };
        let class_ids = columns[self.id_row + 1]
            .conditions
            .iter()
            .map(|condition| condition.value.trim())
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .collect();
        Ok(RequestFilters::new(
            user_filter,
            &draft.hint,
            object_id,
            class_ids,
        ))
    }
}

#[derive(Default)]
enum Mode {
    #[default]
    Navigate,
    Text {
        cursor: usize,
        from_add: bool,
    },
    Menu {
        choices: Vec<Choice>,
        selected: usize,
    },
}

#[derive(Clone, Copy)]
enum Panel {
    Columns,
    ExtraFilter,
    Hint,
}

#[derive(Clone, Copy)]
enum Choice {
    Operator(Operator),
    Boolean(&'static str),
}

impl Choice {
    fn label(self) -> &'static str {
        match self {
            Self::Operator(operator) => operator.label(),
            Self::Boolean(value) => boolean_label(value),
        }
    }
}

struct Editor<'a> {
    columns: &'a [(String, ColumnBase)],
    draft: ColumnFilters,
    row: usize,
    cell: usize,
    position: Position,
    mode: Mode,
    panel: Panel,
    extra_filter: SqlText,
    hint: SqlText,
    default_hint: &'a str,
    error: Option<&'a str>,
    copy_status: Option<String>,
    system: Option<SystemRows>,
}

impl<'a> Editor<'a> {
    fn new(
        columns: &'a [(String, ColumnBase)],
        mut draft: ColumnFilters,
        row: usize,
        seed: Option<Condition>,
    ) -> Self {
        draft.0.resize_with(columns.len(), ColumnFilter::default);
        let row = row.min(columns.len().saturating_sub(1));
        let mut cell = FIRST_VALUE;
        if let Some((filter, seed)) = draft.0.get_mut(row).zip(seed) {
            let conditions = &mut filter.conditions;
            // Opening the editor must not broaden an already filtered row.
            if conditions.is_empty() {
                conditions.push(seed);
            } else if let Some(index) = conditions.iter().position(|condition| *condition == seed) {
                cell += index;
            }
        }
        for (filter, (_, base)) in draft.0.iter_mut().zip(columns) {
            let conditions = &mut filter.conditions;
            if conditions.is_empty() {
                conditions.push(Condition::new(Operator::default_for(base), ""));
            }
        }
        let mut editor = Self {
            columns,
            draft,
            row,
            cell,
            position: Position::default(),
            mode: Mode::Navigate,
            panel: Panel::Columns,
            extra_filter: SqlText::default(),
            hint: SqlText::default(),
            default_hint: "",
            error: None,
            copy_status: None,
            system: None,
        };
        if !columns.is_empty() {
            editor.cell = editor.cell.min(editor.last_cell(row));
        }
        editor
    }

    fn with_system_rows(mut self, system: SystemRows) -> Self {
        self.system = Some(system);
        for filter in &mut self.draft.0[system.id_row..] {
            for condition in &mut filter.conditions {
                condition.operator = Operator::Equal;
            }
        }
        if let Some(id) = system.fixed_id {
            self.draft.0[system.id_row].conditions[0].value = id.to_string();
        }
        self
    }

    fn is_system_row(&self, row: usize) -> bool {
        self.system.is_some_and(|system| row >= system.id_row)
    }

    fn is_id_row(&self, row: usize) -> bool {
        self.system.is_some_and(|system| row == system.id_row)
    }

    fn is_fixed_id(&self, row: usize) -> bool {
        self.system
            .is_some_and(|system| row == system.id_row && system.fixed_id.is_some())
    }

    fn operator(&self, row: usize) -> Operator {
        self.draft.0[row].conditions[0].operator
    }

    fn last_cell(&self, row: usize) -> usize {
        if self.is_id_row(row) {
            FIRST_VALUE
        } else if self.operator(row).needs_value() {
            FIRST_VALUE + self.draft.0[row].conditions.len()
        } else {
            COMPARISON
        }
    }

    fn is_text(&self) -> bool {
        !matches!(self.panel, Panel::Columns) || matches!(self.mode, Mode::Text { .. })
    }

    fn paste(&mut self, text: &str) {
        match self.panel {
            Panel::ExtraFilter => self.extra_filter.paste(text),
            Panel::Hint => self.hint.paste(text),
            Panel::Columns => {
                let Mode::Text { cursor, .. } = &mut self.mode else {
                    return;
                };
                let text: String = text.chars().filter(|ch| !ch.is_control()).collect();
                self.draft.0[self.row].conditions[self.cell - FIRST_VALUE]
                    .value
                    .insert_str(*cursor, &text);
                *cursor += text.len();
            }
        }
        self.error = None;
    }

    fn handle_key(&mut self, key: KeyEvent) {
        if !matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT) {
            return;
        }
        if matches!(key.code, KeyCode::Tab | KeyCode::BackTab) {
            if key.kind == KeyEventKind::Press {
                let reverse = key.code == KeyCode::BackTab || key.modifiers == KeyModifiers::SHIFT;
                if matches!(self.mode, Mode::Text { .. }) {
                    self.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
                }
                self.mode = Mode::Navigate;
                self.panel = match (self.panel, reverse) {
                    (Panel::Columns, false) | (Panel::Hint, true) => Panel::ExtraFilter,
                    (Panel::ExtraFilter, false) | (Panel::Columns, true) => Panel::Hint,
                    (Panel::Hint, false) | (Panel::ExtraFilter, true) => Panel::Columns,
                };
            }
            return;
        }
        let text = match self.panel {
            Panel::Columns => None,
            Panel::ExtraFilter => Some(&mut self.extra_filter),
            Panel::Hint => Some(&mut self.hint),
        };
        if let Some(text) = text {
            if text.handle_key(key.code) {
                self.error = None;
            }
            return;
        }
        if self.columns.is_empty() {
            return;
        }
        self.mode = match std::mem::take(&mut self.mode) {
            Mode::Navigate => self.navigate(key),
            Mode::Text {
                mut cursor,
                mut from_add,
            } => {
                let condition = &mut self.draft.0[self.row].conditions[self.cell - FIRST_VALUE];
                if key.code == KeyCode::Enter && key.kind == KeyEventKind::Press {
                    if condition.operator == Operator::Like
                        && !condition.value.is_empty()
                        && !condition.value.ends_with('%')
                    {
                        condition.value.push('%');
                    }
                    Mode::Navigate
                } else {
                    // Ignore repeats from the shortcut that opened this field.
                    if !from_add || !is_add_key(key.code) || key.kind != KeyEventKind::Repeat {
                        if is_add_key(key.code) {
                            from_add = false;
                        }
                        edit_text(&mut condition.value, &mut cursor, key.code);
                        self.error = None;
                    }
                    Mode::Text { cursor, from_add }
                }
            }
            Mode::Menu {
                choices,
                mut selected,
            } => {
                match key.code {
                    KeyCode::Up => selected = selected.saturating_sub(1),
                    KeyCode::Down => selected = (selected + 1).min(choices.len() - 1),
                    KeyCode::Home => selected = 0,
                    KeyCode::End => selected = choices.len() - 1,
                    KeyCode::Enter if key.kind == KeyEventKind::Press => {
                        self.commit_choice(choices[selected]);
                        return;
                    }
                    _ => {}
                }
                Mode::Menu { choices, selected }
            }
        };
    }

    fn palette_commands(
        &self,
        commands: &mut Vec<palette::Command>,
        target: filter_command::Target<'_>,
    ) {
        use palette::Command;

        commands.extend([
            Command::letter("Применить фильтр", "f", 'f'),
            Command::letter("Сбросить все условия, ExtraFilter и Hint", "c", 'c'),
            Command::key("Перейти к ExtraFilter", "tab", KeyCode::Tab),
            Command::event(
                "Перейти к Hint",
                "shift+tab",
                KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT),
            ),
            Command::key("Выйти без применения фильтра", "esc", KeyCode::Esc),
        ]);
        if !target.ambiguous
            && !target
                .reference
                .is_some_and(|reference| reference.referencing.is_some())
        {
            commands.push(Command::letter("Показать команды для TUI и CLI", "e", 'e'));
        }
        let cell_action = match self.cell {
            NAME => Some("Раскрыть имя колонки"),
            COMPARISON if !self.is_system_row(self.row) => Some("Выбрать сравнение"),
            CASE_SENSITIVE
                if !self.is_system_row(self.row)
                    && supports_case_sensitivity(&self.columns[self.row].1) =>
            {
                Some("Переключить учёт регистра")
            }
            FIRST_VALUE.. if !self.is_id_row(self.row) && self.cell == self.last_cell(self.row) => {
                Some("Добавить пустое условие ИЛИ")
            }
            FIRST_VALUE.. if !self.is_fixed_id(self.row) => Some("Изменить выбранное значение"),
            _ => None,
        };
        if let Some(description) = cell_action {
            commands.push(Command::key(description, "enter", KeyCode::Enter));
        }
        if self.operator(self.row).needs_value() && !self.is_id_row(self.row) {
            commands.push(Command::letter("Добавить условие ИЛИ", "a", 'a'));
        }
        let conditions = &self.draft.0[self.row].conditions;
        if conditions.len() > 1 {
            commands.push(Command::letter("Удалить последнее условие ИЛИ", "r", 'r'));
        }
        if !self.is_fixed_id(self.row) {
            commands.push(Command::without_shortcut(
                "Очистить условия текущей колонки",
                palette::Action::ClearColumn,
            ));
            if self.operator(self.row).needs_value()
                && (FIRST_VALUE..FIRST_VALUE + conditions.len()).contains(&self.cell)
            {
                commands.push(Command::key(
                    "Удалить выбранное значение",
                    "delete",
                    KeyCode::Delete,
                ));
            }
        }
    }

    fn clear_column(&mut self) {
        let mut operator = self.operator(self.row);
        if !operator.needs_value() {
            operator = Operator::default_for(&self.columns[self.row].1);
        }
        let values = &mut self.draft.0[self.row].conditions;
        values.truncate(1);
        values[0] = Condition::new(operator, "");
        self.cell = FIRST_VALUE;
        self.error = None;
    }

    fn navigate(&mut self, key: KeyEvent) -> Mode {
        match key.code {
            KeyCode::Left => self.cell = self.cell.saturating_sub(1),
            KeyCode::Right => self.cell = (self.cell + 1).min(self.last_cell(self.row)),
            KeyCode::Up | KeyCode::Down => {
                self.row = if key.code == KeyCode::Up {
                    self.row.saturating_sub(1)
                } else {
                    (self.row + 1).min(self.columns.len() - 1)
                };
                self.cell = self.cell.min(self.last_cell(self.row));
            }
            KeyCode::Enter | KeyCode::Char(' ')
                if self.cell == CASE_SENSITIVE
                    && key.kind == KeyEventKind::Press
                    && !self.is_system_row(self.row)
                    && supports_case_sensitivity(&self.columns[self.row].1) =>
            {
                let filter = &mut self.draft.0[self.row];
                filter.case_sensitive = !filter.case_sensitive;
                self.error = None;
            }
            KeyCode::Enter if key.kind == KeyEventKind::Press => return self.activate_cell(),
            code if is_add_key(code) && letter_shortcut(key) => {
                if self.add_alternative() {
                    let mut mode = self.activate_cell();
                    if let Mode::Text { from_add, .. } = &mut mode {
                        *from_add = true;
                    }
                    return mode;
                }
            }
            KeyCode::Char('r' | 'R' | 'к' | 'К') if letter_shortcut(key) => {
                let values = &mut self.draft.0[self.row].conditions;
                if values.len() > 1 {
                    values.pop();
                    self.cell = self.cell.min(FIRST_VALUE + values.len() - 1);
                    self.error = None;
                }
            }
            KeyCode::Delete | KeyCode::F(3)
                if key.kind == KeyEventKind::Press && !self.is_fixed_id(self.row) =>
            {
                if (FIRST_VALUE..FIRST_VALUE + self.draft.0[self.row].conditions.len())
                    .contains(&self.cell)
                    && self.operator(self.row).needs_value()
                {
                    let operator = self.operator(self.row);
                    let values = &mut self.draft.0[self.row].conditions;
                    if values.len() == 1 {
                        values[0] = Condition::new(operator, "");
                    } else {
                        values.remove(self.cell - FIRST_VALUE);
                    }
                    self.error = None;
                }
            }
            KeyCode::Char('c' | 'C' | 'с' | 'С') if letter_shortcut(key) => {
                let mut reset = Self::new(
                    self.columns,
                    ColumnFilters::new(self.columns.len()),
                    0,
                    None,
                );
                if let Some(system) = self.system {
                    reset = reset.with_system_rows(system);
                }
                reset.default_hint = self.default_hint;
                reset.hint.value = self.default_hint.to_owned();
                *self = reset;
            }
            _ => {}
        }
        Mode::Navigate
    }

    fn add_alternative(&mut self) -> bool {
        let operator = self.operator(self.row);
        if !operator.needs_value() || self.is_id_row(self.row) {
            return false;
        }
        let values = &mut self.draft.0[self.row].conditions;
        self.cell = FIRST_VALUE + values.len();
        values.push(Condition::new(operator, ""));
        self.error = None;
        true
    }

    fn activate_cell(&mut self) -> Mode {
        if self.is_fixed_id(self.row) {
            return Mode::Navigate;
        }
        let base = &self.columns[self.row].1;
        let operator = self.operator(self.row);
        match self.cell {
            COMPARISON if self.is_system_row(self.row) => Mode::Navigate,
            COMPARISON => {
                let options = Operator::choices(base);
                let selected = options
                    .iter()
                    .position(|&option| option == operator)
                    .unwrap_or(0);
                Mode::Menu {
                    choices: options.iter().copied().map(Choice::Operator).collect(),
                    selected,
                }
            }
            FIRST_VALUE.. if !self.is_id_row(self.row) && self.cell == self.last_cell(self.row) => {
                self.add_alternative();
                Mode::Navigate
            }
            FIRST_VALUE.. => {
                let condition = &self.draft.0[self.row].conditions[self.cell - FIRST_VALUE];
                if *base == ColumnBase::Boolean {
                    let values = ["true", "false", ""];
                    let selected = values
                        .iter()
                        .position(|&value| value == condition.value)
                        .unwrap_or(values.len() - 1);
                    Mode::Menu {
                        choices: values.into_iter().map(Choice::Boolean).collect(),
                        selected,
                    }
                } else {
                    Mode::Text {
                        cursor: condition.value.len(),
                        from_add: false,
                    }
                }
            }
            _ => Mode::Navigate,
        }
    }

    fn commit_choice(&mut self, choice: Choice) {
        match choice {
            Choice::Operator(operator) => {
                for condition in &mut self.draft.0[self.row].conditions {
                    condition.operator = operator;
                }
            }
            Choice::Boolean(value) => {
                self.draft.0[self.row].conditions[self.cell - FIRST_VALUE].value = value.into();
            }
        }
        self.error = None;
    }

    fn render(
        &mut self,
        frame: &mut Frame,
        source: &Source<'_>,
        scroll_target: Option<ScrollTarget>,
        scroll_step: usize,
        focused: bool,
    ) -> Option<ScrollTarget> {
        let height = frame.area().height;
        let table_focused = matches!(self.panel, Panel::Columns);
        let status_height = u16::from(self.error.is_some() && height > 1);
        let footer_height = u16::from(table_focused || height > status_height + 1);
        let fields_height = match height.saturating_sub(status_height + footer_height) {
            14.. => 5,
            10.. => 3,
            4.. => 1,
            _ => 0,
        };
        let extra_height = fields_height.max(u16::from(matches!(self.panel, Panel::ExtraFilter)));
        let hint_height = fields_height.max(u16::from(matches!(self.panel, Panel::Hint)));
        let [table_area, extra_area, hint_area, status, footer] = Layout::vertical([
            Constraint::Fill(1),
            Constraint::Length(extra_height),
            Constraint::Length(hint_height),
            Constraint::Length(status_height),
            Constraint::Length(footer_height),
        ])
        .areas(frame.area());
        let menu_open = matches!(self.mode, Mode::Menu { .. });
        let border_type = menu_border_type(focused && table_focused && !menu_open);
        let (mut block, borders) = data_block(
            table_area,
            1 + u16::from(!self.columns.is_empty()),
            border_type,
        );
        if borders.contains(Borders::TOP) {
            block = block.title(view_title("Фильтр", source.names, border_type));
        }
        let body = block.inner(table_area);
        frame.render_widget(block, table_area);
        if let Some(error) = self.error {
            frame.render_widget(Paragraph::new(error), status);
        }
        render_footer(
            frame,
            footer,
            source.connection,
            self.copy_status
                .as_deref()
                .or(self.error.filter(|_| status.is_empty())),
        );
        let target = if self.columns.is_empty() {
            frame.render_widget(Paragraph::new("Нет отображаемых колонок"), body);
            None
        } else {
            self.render_grid(frame, body, scroll_target, scroll_step)
        };
        self.extra_filter.render(
            frame,
            extra_area,
            "ExtraFilter",
            focused && matches!(self.panel, Panel::ExtraFilter),
        );
        self.hint.render(
            frame,
            hint_area,
            "Hint",
            focused && matches!(self.panel, Panel::Hint),
        );
        if let Mode::Menu { choices, selected } = &self.mode {
            render_menu(frame, popup_area(frame.area()), choices, *selected);
        }
        target.filter(|_| table_focused)
    }

    fn render_grid(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        scroll_target: Option<ScrollTarget>,
        scroll_step: usize,
    ) -> Option<ScrollTarget> {
        let last_cell = (0..self.columns.len())
            .map(|row| self.last_cell(row))
            .max()
            .unwrap_or(COMPARISON);
        let mut headers = [
            "№",
            "Имя колонки",
            "Base",
            "Учитывать регистр",
            "Тип сравнения",
            "Значение",
        ]
        .map(String::from)
        .to_vec();
        if last_cell > FIRST_VALUE {
            headers.extend((1..last_cell - FIRST_VALUE).map(|index| format!("ИЛИ {index}")));
            headers.push("Добавить".into());
        }
        let mut rows: Vec<_> = self
            .columns
            .iter()
            .enumerate()
            .map(|(row, (name, base))| {
                let mut cells = self.row_cells(row, name, base);
                cells.resize_with(headers.len(), String::new);
                cells
            })
            .collect();
        self.position.row = self.row;
        self.position.column = self.cell;
        let mut grid = Grid::new(&headers, &rows, &self.position);
        grid.scale_column_width(FIRST_VALUE, 2);
        if let Mode::Text { cursor, .. } = self.mode {
            let value = &mut rows[self.row][self.cell];
            *value = cursor_text(value, cursor, grid.selected_width(area.width));
        }
        let target = grid.render(frame, area, &headers, &rows, scroll_target, scroll_step);
        self.position = grid.position();
        target.filter(|_| self.cell == NAME)
    }

    fn row_cells(&self, row: usize, name: &str, base: &ColumnBase) -> Vec<String> {
        let operator = self.operator(row);
        let filter = &self.draft.0[row];
        let checkbox = if self.is_system_row(row) || !supports_case_sensitivity(base) {
            ""
        } else if filter.case_sensitive {
            "[✓]"
        } else {
            "[ ]"
        };
        let mut cells = vec![
            if self.is_system_row(row) {
                String::new()
            } else {
                format!("C_{}", row + 1)
            },
            name.into(),
            base.as_str().into(),
            checkbox.into(),
            operator.label().into(),
        ];
        if operator.needs_value() {
            for condition in &filter.conditions {
                let value = if *base == ColumnBase::Boolean {
                    boolean_label(&condition.value)
                } else {
                    &condition.value
                };
                cells.push(value.into());
            }
            if !self.is_id_row(row) {
                cells.push("+".into());
            }
        }
        cells
    }
}

fn boolean_label(value: &str) -> &str {
    match value {
        "true" => "Да",
        "false" => "Нет",
        "" => "Без условия",
        _ => value,
    }
}

fn popup_area(mut area: Rect) -> Rect {
    if area.height > 1 {
        area.height -= 1;
    } else if area.width >= 64 {
        // On a single row, keep the build label to the left of the prompt.
        let left_width = area.width / 2;
        area.x += left_width;
        area.width -= left_width;
    }
    area
}

fn render_menu(frame: &mut Frame, area: Rect, choices: &[Choice], selected: usize) {
    if area.is_empty() {
        return;
    }
    let width = area.width.min(28);
    let bordered = width > 2 && area.height > 2;
    let border = if bordered { 2 } else { 0 };
    let visible = choices.len().min(usize::from(area.height - border));
    let height = u16::try_from(visible).unwrap_or_default() + border;
    let popup = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );
    let first = (selected + 1).saturating_sub(visible);
    let lines = choices
        .iter()
        .enumerate()
        .skip(first)
        .take(visible)
        .map(|(index, choice)| {
            Line::styled(
                choice.label(),
                if index == selected {
                    SELECTION_STYLE
                } else {
                    Style::default()
                },
            )
        })
        .collect::<Vec<_>>();
    let mut menu = Paragraph::new(lines);
    if bordered {
        let title = match choices[0] {
            Choice::Operator(_) => " Тип сравнения ",
            Choice::Boolean(_) => " Значение ",
        };
        menu = menu.block(popup_block().title(title));
    }
    frame.render_widget(Clear, popup);
    frame.render_widget(menu, popup);
}

fn edit_text(value: &mut String, cursor: &mut usize, code: KeyCode) {
    let previous = value[..*cursor]
        .char_indices()
        .next_back()
        .map_or(0, |(index, _)| index);
    let next = value[*cursor..]
        .chars()
        .next()
        .map_or(*cursor, |ch| *cursor + ch.len_utf8());
    match code {
        KeyCode::Char(ch) if !ch.is_control() => {
            value.insert(*cursor, ch);
            *cursor += ch.len_utf8();
        }
        KeyCode::Backspace => {
            value.drain(previous..*cursor);
            *cursor = previous;
        }
        KeyCode::Delete => {
            value.drain(*cursor..next);
        }
        KeyCode::Left => *cursor = previous,
        KeyCode::Right => *cursor = next,
        KeyCode::Home => *cursor = 0,
        KeyCode::End => *cursor = value.len(),
        _ => {}
    }
}

fn cursor_text(value: &str, cursor: usize, width: u16) -> String {
    let (prefix, suffix) = value.split_at(cursor);
    let prefix = single_line(prefix);
    let span = Span::raw(prefix.as_ref());
    let mut visible = span.width();
    let mut start = 0;
    for grapheme in span.styled_graphemes(Style::default()) {
        if visible < usize::from(width.max(1)) {
            break;
        }
        visible = visible.saturating_sub(Span::raw(grapheme.symbol).width());
        start += grapheme.symbol.len();
    }
    format!("{}▏{}", &prefix[start..], single_line(suffix))
}

#[cfg(test)]
mod tests {
    const TARGET: filter_command::Target<'static> = filter_command::Target {
        class_id: "ACCOUNT",
        view: "DETAIL",
        reference: None,
        ambiguous: false,
        view_hint: "",
    };
    use super::*;
    use ratatui::backend::TestBackend;

    #[test]
    fn sql_fields_are_visible_below_the_table_while_editing() {
        let columns = [("A visible column".into(), ColumnBase::String)];
        let mut editor = Editor::new(&columns, ColumnFilters::new(1), 0, None);
        editor.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        editor.paste("C_1 IS NULL\nOR C_1 = 5");
        editor.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        editor.paste("ALL_ROWS");
        let source = Source {
            target: TARGET,
            names: ["V", "View"],
            columns: &columns,
            connection: "",
            default_hint: "",
            pipe: None,
            error: None,
        };
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
        terminal
            .draw(|frame| {
                editor.render(frame, &source, None, 0, true);
            })
            .unwrap();
        let screen: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(screen.starts_with("┌ Фильтр │ V │ View "), "{screen}");
        let table = screen.find("A visible column").expect(&screen);
        let extra = screen.find("C_1 IS NULL").expect(&screen);
        let hint = screen.find("ALL_ROWS").expect(&screen);
        assert!(table < extra && extra < hint, "{screen}");
        assert!(screen.contains("OR C_1 = 5"), "{screen}");
        assert!(!screen.contains("Tab:"), "{screen}");
    }

    #[test]
    fn filter_shortcut_accepts_both_layouts_and_only_presses() {
        for ch in ['f', 'F', 'а', 'А'] {
            for modifiers in [KeyModifiers::NONE, KeyModifiers::SHIFT] {
                assert!(opens(KeyEvent::new(KeyCode::Char(ch), modifiers)));
            }
            assert!(!opens(KeyEvent::new(
                KeyCode::Char(ch),
                KeyModifiers::CONTROL
            )));
            assert!(!opens(KeyEvent::new_with_kind(
                KeyCode::Char(ch),
                KeyModifiers::NONE,
                KeyEventKind::Repeat
            )));
        }
    }

    #[test]
    fn seed_keeps_full_value_and_selects_its_grid_row_without_editing() {
        let columns = [
            ("Text".into(), ColumnBase::String),
            ("Name".into(), ColumnBase::String),
        ];
        let mut editor = Editor::new(
            &columns,
            ColumnFilters::new(2),
            1,
            Some(Condition::new(Operator::Equal, "A long cell value")),
        );
        assert_eq!((editor.row, editor.cell), (1, FIRST_VALUE));
        editor.handle_key(KeyEvent::new(KeyCode::Char('X'), KeyModifiers::NONE));
        assert_eq!(editor.draft.0[1].conditions[0].value, "A long cell value");
    }

    #[test]
    fn filter_editor_shows_unknown_column_type() {
        let column: as2mca_api::responses::Column = quick_xml::de::from_str(
            r#"<Column Name="Future" Width="12" Align="0" Position="1" Qual="FUTURE" Alias="C_FUTURE" Base="FUTURE_TYPE" IsSizeable="1" IsInvisible="0" AbilityPerformOperation="false"/>"#,
        )
        .unwrap();
        let columns = [(column.name, column.base)];
        let mut editor = Editor::new(&columns, ColumnFilters::new(1), 0, None);
        let source = Source {
            target: TARGET,
            names: ["V", "View"],
            columns: &columns,
            connection: "",
            default_hint: "",
            pipe: None,
            error: None,
        };
        let mut terminal = Terminal::new(TestBackend::new(80, 10)).unwrap();
        terminal
            .draw(|frame| {
                editor.render(frame, &source, None, 0, true);
            })
            .unwrap();
        let screen: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(screen.contains("FUTURE_TYPE"), "{screen}");
    }

    #[test]
    fn short_terminal_shows_the_selected_row_and_error() {
        let columns = [("Date".into(), ColumnBase::Date)];
        let mut editor = Editor::new(
            &columns,
            ColumnFilters::new(1),
            0,
            Some(Condition::new(Operator::Equal, "31/02/2026")),
        );
        editor.error = Some("Дата недействительна");
        let source = Source {
            target: TARGET,
            names: ["V", "View"],
            columns: &columns,
            connection: "",
            default_hint: "",
            pipe: None,
            error: None,
        };
        let mut terminal = Terminal::new(TestBackend::new(80, 4)).unwrap();
        terminal
            .draw(|frame| {
                editor.render(frame, &source, None, 0, true);
            })
            .unwrap();
        let screen: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(screen.contains("C_1"), "{screen}");
        assert!(screen.contains("31/02/2026"), "{screen}");
        assert!(screen.contains("Дата недействительна"), "{screen}");
    }

    #[test]
    fn help_keeps_the_footer_visible_in_a_short_filter_screen() {
        let mut terminal = Terminal::new(TestBackend::new(80, 5)).unwrap();
        let source = Source {
            target: TARGET,
            names: ["V", "View"],
            columns: &[],
            connection: "",
            default_hint: "",
            pipe: None,
            error: None,
        };
        let mut keys = [KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE)].into_iter();
        let result = edit(
            &mut terminal,
            source,
            ViewFilterDraft::default(),
            0,
            None,
            &mut |_| {
                keys.next()
                    .map(|key| Some(Event::Key(key)))
                    .ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))
            },
        );
        assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::UnexpectedEof));

        let footer: String = (0..80)
            .map(|x| terminal.backend().buffer()[(x, 4)].symbol())
            .collect();
        assert!(
            footer.starts_with("termnav ") && !footer.contains("команды"),
            "{footer}"
        );
    }

    #[test]
    fn single_row_filter_shows_the_exit_prompt() {
        let mut terminal = Terminal::new(TestBackend::new(80, 1)).unwrap();
        let source = Source {
            target: TARGET,
            names: ["V", "View"],
            columns: &[],
            connection: "",
            default_hint: "",
            pipe: None,
            error: None,
        };
        let mut keys = [KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)].into_iter();
        let result = edit(
            &mut terminal,
            source,
            ViewFilterDraft::default(),
            0,
            None,
            &mut |_| {
                keys.next()
                    .map(|key| Some(Event::Key(key)))
                    .ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))
            },
        );
        assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::UnexpectedEof));

        let row: String = (0..80)
            .map(|x| terminal.backend().buffer()[(x, 0)].symbol())
            .collect();
        assert!(
            row.starts_with(concat!("termnav ", env!("CARGO_PKG_VERSION"))),
            "{row}"
        );
        assert!(row.contains("Выйти?"), "{row}");
        assert!(row.contains("Выйти (q)"), "{row}");
        assert!(row.contains("Отмена (Esc)"), "{row}");
        assert!(!row.contains("Ctrl+C"), "{row}");
    }

    #[test]
    fn grid_shows_alternatives_in_one_row_and_centers_the_operator_menu() {
        let columns = [("Полное имя".into(), ColumnBase::String)];
        let draft = draft_with_conditions([vec![
            Condition::new(Operator::Like, "Первое"),
            Condition::new(Operator::Like, "Второе"),
        ]]);
        let mut editor = Editor::new(&columns, draft, 0, None);
        let source = Source {
            target: TARGET,
            names: ["V", "View"],
            columns: &columns,
            connection: "",
            default_hint: "",
            pipe: None,
            error: None,
        };
        let width = 120;
        let mut terminal = Terminal::new(TestBackend::new(width, 20)).unwrap();
        terminal
            .draw(|frame| {
                editor.render(frame, &source, None, 0, true);
            })
            .unwrap();
        let row = |backend: &TestBackend, y: u16| {
            (0..width)
                .map(|x| backend.buffer()[(x, y)].symbol())
                .collect::<String>()
        };
        let title = row(terminal.backend(), 0);
        assert!(title.starts_with("┏ Фильтр ┃ V ┃ View "), "{title}");
        let header = row(terminal.backend(), 1);
        let headers = [
            "№",
            "Имя колонки",
            "Base",
            "Учитывать регистр",
            "Тип сравнения",
            "Значение",
            "ИЛИ 1",
        ];
        let positions = headers.map(|text| header.find(text).unwrap_or_else(|| panic!("{header}")));
        assert!(
            positions.windows(2).all(|pair| pair[0] < pair[1]),
            "{header}"
        );
        let value_header = &header[positions[FIRST_VALUE]..positions[FIRST_VALUE + 1]];
        assert_eq!(value_header.chars().count(), 17, "{header}");
        let grid_row = row(terminal.backend(), 2);
        for text in [
            "C_1",
            "Полное имя",
            "STRING",
            "[ ]",
            "LIKE",
            "Первое",
            "Второе",
            "+",
        ] {
            assert!(grid_row.contains(text), "{grid_row}");
        }
        let footer = row(terminal.backend(), 19);
        assert!(!footer.contains("горячие клавиши"), "{footer}");
        for key in [KeyCode::Left, KeyCode::Left, KeyCode::Enter] {
            editor.handle_key(KeyEvent::new(key, KeyModifiers::NONE));
        }
        terminal
            .draw(|frame| {
                editor.render(frame, &source, None, 0, true);
            })
            .unwrap();
        assert!(row(terminal.backend(), 2).contains("[✓]"));
        for key in [KeyCode::Right, KeyCode::Enter] {
            editor.handle_key(KeyEvent::new(key, KeyModifiers::NONE));
        }
        terminal
            .draw(|frame| {
                editor.render(frame, &source, None, 0, true);
            })
            .unwrap();
        let top = row(terminal.backend(), 3);
        assert!(
            top.chars()
                .skip(46)
                .collect::<String>()
                .starts_with("┏ Тип сравнения "),
            "{top}"
        );
    }

    #[test]
    fn seeding_does_not_add_an_alternative_to_an_existing_comparison() {
        let columns = [("Text".into(), ColumnBase::String)];
        let editor = Editor::new(
            &columns,
            draft_with_conditions([vec![Condition::new(Operator::NotEqual, "A")]]),
            0,
            Some(Condition::new(Operator::Equal, "B")),
        );
        assert_eq!(
            editor.draft.0[0].conditions,
            [Condition::new(Operator::NotEqual, "A")]
        );
    }

    #[test]
    fn plus_keeps_both_preceding_values_visible_when_they_fit() {
        let columns = [("Name".into(), ColumnBase::String)];
        let source = Source {
            target: TARGET,
            names: ["V", "View"],
            columns: &columns,
            connection: "",
            default_hint: "",
            pipe: None,
            error: None,
        };
        let mut editor = Editor::new(
            &columns,
            draft_with_conditions([["One", "Two", "Three"]
                .map(|value| Condition::new(Operator::Equal, value))
                .to_vec()]),
            0,
            None,
        );
        editor.cell = editor.last_cell(0);
        let mut terminal = Terminal::new(TestBackend::new(80, 10)).unwrap();
        terminal
            .draw(|frame| {
                editor.render(frame, &source, None, 0, true);
            })
            .unwrap();
        let row: String = (0..80)
            .map(|x| terminal.backend().buffer()[(x, 2)].symbol())
            .collect();
        for value in ["Two", "Three", "+"] {
            assert!(row.contains(value), "{row}");
        }
    }

    #[test]
    fn alternative_shortcuts_work_in_both_layouts_and_only_on_the_focused_row() {
        let columns = [
            ("Current".into(), ColumnBase::String),
            ("Other".into(), ColumnBase::String),
        ];
        for (add, delete) in [('a', 'r'), ('A', 'R'), ('ф', 'к'), ('Ф', 'К')] {
            let mut editor = Editor::new(
                &columns,
                draft_with_conditions([
                    vec![Condition::new(Operator::Like, "one")],
                    vec![Condition::new(Operator::Like, "other")],
                ]),
                0,
                None,
            );
            let key = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE);
            let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
            editor.handle_key(key(add));
            assert_eq!(
                (editor.draft.0[0].conditions.len(), editor.cell),
                (2, FIRST_VALUE + 1)
            );
            editor.handle_key(key('X'));
            editor.handle_key(enter);
            assert_eq!(editor.draft.0[0].conditions[1].value, "X%");
            editor.handle_key(key(delete));
            editor.handle_key(key(delete));
            assert_eq!(editor.draft.0[0].conditions[0].value, "one");
            assert_eq!(
                (editor.draft.0[0].conditions.len(), editor.cell),
                (1, FIRST_VALUE)
            );
            editor.handle_key(key(add));
            editor.handle_key(enter);
            editor.clear_column();
            assert_eq!(
                editor.draft.0[0].conditions,
                [Condition::new(Operator::Like, "")]
            );
            assert_eq!(
                editor.draft.0[1].conditions,
                [Condition::new(Operator::Like, "other")]
            );
        }
    }

    #[test]
    fn escape_returns_from_value_editing_to_the_filter() {
        for base in [ColumnBase::String, ColumnBase::Boolean] {
            let columns = [("Value".into(), base)];
            let mut terminal = Terminal::new(TestBackend::new(80, 10)).unwrap();
            let mut keys = [
                KeyCode::Enter,
                KeyCode::Down,
                KeyCode::Esc,
                KeyCode::Char('f'),
            ]
            .into_iter();
            let action = edit(
                &mut terminal,
                Source {
                    target: TARGET,
                    names: ["V", "View"],
                    columns: &columns,
                    connection: "",
                    default_hint: "",
                    pipe: None,
                    error: None,
                },
                ViewFilterDraft::default(),
                0,
                None,
                &mut |_| {
                    let code = keys.next().expect("expected the filter to apply");
                    Ok(Some(Event::Key(KeyEvent::new(code, KeyModifiers::NONE))))
                },
            )
            .unwrap();
            assert!(
                matches!(action, Action::Apply(_, None)),
                "{:?}",
                columns[0].1
            );
        }
    }

    #[test]
    fn reset_shortcut_clears_every_column_in_both_layouts() {
        let columns = [
            ("Text".into(), ColumnBase::String),
            ("Flag".into(), ColumnBase::Boolean),
        ];
        for (ch, modifiers) in [
            ('c', KeyModifiers::NONE),
            ('C', KeyModifiers::SHIFT),
            ('с', KeyModifiers::NONE),
            ('С', KeyModifiers::SHIFT),
        ] {
            let mut draft = draft_with_conditions([
                vec![
                    Condition::new(Operator::Equal, "one"),
                    Condition::new(Operator::Equal, "two"),
                ],
                vec![Condition::new(Operator::IsNull, "")],
            ]);
            draft.0[0].case_sensitive = true;
            let mut editor = Editor::new(&columns, draft.clone(), 1, None);
            editor.handle_key(KeyEvent::new(KeyCode::F(4), KeyModifiers::NONE));
            assert_eq!(editor.draft.0, draft.0);
            editor.handle_key(KeyEvent::new(KeyCode::Char(ch), modifiers));
            assert_eq!(
                editor.draft.0[0].conditions,
                [Condition::new(Operator::Like, "")]
            );
            assert_eq!(
                editor.draft.0[1].conditions,
                [Condition::new(Operator::Equal, "")]
            );
            assert!(!editor.draft.0[0].case_sensitive);
        }
    }

    #[test]
    fn holding_add_does_not_insert_the_shortcut_into_the_new_value() {
        let columns = [("Text".into(), ColumnBase::String)];
        for ch in ['a', 'Ф'] {
            let mut editor = Editor::new(&columns, ColumnFilters::new(1), 0, None);
            let mut repeats = help::KeyRepeats::default();
            for kind in [
                KeyEventKind::Press,
                KeyEventKind::Press,
                KeyEventKind::Release,
                KeyEventKind::Press,
            ] {
                let event = Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Char(ch),
                    KeyModifiers::NONE,
                    kind,
                ));
                if let Event::Key(key) = repeats.normalize(event)
                    && key.kind != KeyEventKind::Release
                {
                    editor.handle_key(key);
                }
            }
            assert_eq!(editor.draft.0[0].conditions.len(), 2);
            assert_eq!(editor.draft.0[0].conditions[1].value, ch.to_string());
        }
    }

    #[test]
    fn adding_a_boolean_alternative_opens_its_value_picker() {
        let columns = [("Flag".into(), ColumnBase::Boolean)];
        let mut editor = Editor::new(&columns, ColumnFilters::new(1), 0, None);
        for code in [KeyCode::Char('a'), KeyCode::Home, KeyCode::Enter] {
            editor.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
        }
        assert_eq!(editor.draft.0[0].conditions[1].value, "true");
    }

    #[test]
    fn boolean_picker_labels_and_focus_match_copied_values() {
        let columns = [("Flag".into(), ColumnBase::Boolean)];
        for (value, expected_index) in [("true", 0), ("1", 0), ("false", 1), ("0", 1)] {
            let seed = Condition::from_cell(&ColumnBase::Boolean, Some(value));
            let mut editor = Editor::new(&columns, ColumnFilters::new(1), 0, seed);
            editor.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
            let Mode::Menu { choices, selected } = editor.mode else {
                panic!("expected a value picker");
            };
            let labels: Vec<_> = choices.into_iter().map(Choice::label).collect();
            assert_eq!(labels, ["Да", "Нет", "Без условия"]);
            assert_eq!(selected, expected_index, "{value}");
        }
    }

    #[test]
    fn missing_boolean_cell_focuses_the_null_operator() {
        let columns = [("Flag".into(), ColumnBase::Boolean)];
        let seed = Condition::from_cell(&ColumnBase::Boolean, None);
        let mut editor = Editor::new(&columns, ColumnFilters::new(1), 0, seed);
        assert_eq!(editor.cell, COMPARISON);
        editor.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let Mode::Menu { choices, selected } = editor.mode else {
            panic!("expected an operator picker");
        };
        let labels: Vec<_> = choices.into_iter().map(Choice::label).collect();
        assert_eq!(labels, ["=", "IS NULL", "IS NOT NULL"]);
        assert_eq!(selected, 1);
    }

    #[test]
    fn boolean_null_check_replaces_all_alternatives_on_apply() {
        let columns = [("Flag".into(), ColumnBase::Boolean)];
        let mut terminal = Terminal::new(TestBackend::new(80, 10)).unwrap();
        let draft = draft_with_conditions([vec![
            Condition::new(Operator::Equal, "true"),
            Condition::new(Operator::Equal, "false"),
        ]]);
        let mut keys = [
            KeyCode::Left,
            KeyCode::Enter,
            KeyCode::End,
            KeyCode::Enter,
            KeyCode::Char('f'),
        ]
        .into_iter();
        let action = edit(
            &mut terminal,
            Source {
                target: TARGET,
                names: ["V", "View"],
                columns: &columns,
                connection: "",
                default_hint: "",
                pipe: None,
                error: None,
            },
            ViewFilterDraft {
                columns: draft,
                ..Default::default()
            },
            0,
            None,
            &mut |_| {
                let code = keys.next().expect("expected the filter to apply");
                Ok(Some(Event::Key(KeyEvent::new(code, KeyModifiers::NONE))))
            },
        )
        .unwrap();
        let Action::Apply(applied, Some(request)) = action else {
            panic!("expected an applied null check");
        };
        assert_eq!(
            applied.columns.0[0].conditions,
            [Condition::new(Operator::IsNotNull, "")]
        );
        let xml = quick_xml::se::to_string(&request.user_filter.unwrap().as_borrowed()).unwrap();
        assert!(
            xml.contains("<AND><SimpleFilter ColumnName=\"C_1\" Operator=\"IS NOT NULL\"/></AND>"),
            "{xml}"
        );
    }

    #[test]
    fn only_string_and_memo_can_toggle_case_sensitivity() {
        for (base, expected) in [
            (ColumnBase::Boolean, false),
            (ColumnBase::Number, false),
            (ColumnBase::Date, false),
            (ColumnBase::Reference, false),
            (ColumnBase::Collection, false),
            (ColumnBase::Ole, false),
            (ColumnBase::Null, false),
            (ColumnBase::State, false),
            (ColumnBase::String, true),
            (ColumnBase::Memo, true),
        ] {
            let columns = [("Value".into(), base)];
            for code in [KeyCode::Enter, KeyCode::Char(' ')] {
                let mut editor = Editor::new(&columns, ColumnFilters::new(1), 0, None);
                editor.cell = CASE_SENSITIVE;
                editor.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
                assert_eq!(
                    editor.draft.0[0].case_sensitive, expected,
                    "{:?}",
                    columns[0].1
                );
            }
        }
    }

    #[test]
    fn confirming_like_text_adds_one_suffix_to_nonempty_patterns() {
        let columns = [("Text".into(), ColumnBase::String)];
        for (input, expected) in [("afdcrRкК", "afdcrRкК%"), ("abc%", "abc%"), ("", "")] {
            let mut editor = Editor::new(&columns, ColumnFilters::new(1), 0, None);
            let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
            editor.handle_key(enter);
            for ch in input.chars() {
                editor.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
            }
            editor.handle_key(enter);
            assert_eq!(
                editor.draft.0[0].conditions[0],
                Condition::new(Operator::Like, expected)
            );
        }
    }

    #[test]
    fn focused_long_name_scrolls_and_enter_opens_its_full_value() {
        let name = "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
        let columns = [(name.into(), ColumnBase::String)];
        let mut terminal = Terminal::new(TestBackend::new(60, 8)).unwrap();
        let mut stage = 0;
        let action = edit(
            &mut terminal,
            Source {
                target: TARGET,
                names: ["V", "View"],
                columns: &columns,
                connection: "",
                default_hint: "",
                pipe: None,
                error: None,
            },
            ViewFilterDraft::default(),
            0,
            None,
            &mut |timeout| {
                stage += 1;
                if stage == 5 {
                    assert!(timeout.is_some());
                    return Ok(None);
                }
                let code = match stage {
                    1..=4 => KeyCode::Left,
                    6 => KeyCode::Enter,
                    7 => KeyCode::Esc,
                    8 => KeyCode::Char('А'),
                    _ => panic!("closing the value popup should return to the editor"),
                };
                Ok(Some(Event::Key(KeyEvent::new(code, KeyModifiers::NONE))))
            },
        )
        .unwrap();
        assert!(matches!(action, Action::Apply(_, None)));
        assert_eq!(stage, 8);
    }

    fn draft_with_conditions<const N: usize>(rows: [Vec<Condition>; N]) -> ColumnFilters {
        ColumnFilters(
            rows.into_iter()
                .map(|conditions| ColumnFilter {
                    conditions,
                    ..Default::default()
                })
                .collect(),
        )
    }
}
