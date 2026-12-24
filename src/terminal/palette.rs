use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Alignment, Position, Rect},
    style::Color,
    text::{Line, Span},
    widgets::{Clear, Paragraph},
};

use super::{SELECTION_STYLE, clip_menu_label, help::Section, popup_block};

#[derive(Clone, Copy)]
pub(super) enum Action {
    Key(KeyEvent),
    ClearColumn,
    ClearLog,
}

#[derive(Clone, Copy)]
pub(super) struct Command {
    description: &'static str,
    shortcut: &'static str,
    action: Action,
}

impl Command {
    pub(super) fn letter(description: &'static str, shortcut: &'static str, letter: char) -> Self {
        Self::key(description, shortcut, KeyCode::Char(letter))
    }

    pub(super) fn key(description: &'static str, shortcut: &'static str, code: KeyCode) -> Self {
        Self::event(
            description,
            shortcut,
            KeyEvent::new(code, KeyModifiers::NONE),
        )
    }

    pub(super) fn event(description: &'static str, shortcut: &'static str, key: KeyEvent) -> Self {
        Self {
            description,
            shortcut,
            action: Action::Key(key),
        }
    }

    pub(super) fn without_shortcut(description: &'static str, action: Action) -> Self {
        Self {
            description,
            shortcut: "",
            action,
        }
    }
}

#[derive(Default)]
pub(super) struct Palette(Option<Search>);

struct Search {
    commands: Vec<Command>,
    query: String,
    matches: Vec<Command>,
    selected: usize,
    offset: usize,
    visible: usize,
}

impl Palette {
    pub(super) fn is_open(&self) -> bool {
        self.0.is_some()
    }

    pub(super) fn paste(&mut self, text: &str) -> bool {
        let Some(search) = &mut self.0 else {
            return false;
        };
        search
            .query
            .extend(text.chars().filter(|ch| !ch.is_control()));
        search.filter();
        true
    }

    pub(super) fn route(
        &mut self,
        key: KeyEvent,
        section: Option<Section>,
        has_pipe: bool,
        extend: impl FnOnce(&mut Vec<Command>),
    ) -> Option<Action> {
        if let Some(search) = &mut self.0 {
            match (key.code, key.kind, key.modifiers) {
                (KeyCode::Esc, KeyEventKind::Press, _) => self.0 = None,
                (KeyCode::Enter, KeyEventKind::Press, KeyModifiers::NONE)
                    if search.visible != 0 =>
                {
                    let action = search.matches.get(search.selected)?.action;
                    self.0 = None;
                    return Some(action);
                }
                (_, KeyEventKind::Release, _) => {}
                (KeyCode::Up, _, _) if search.visible != 0 => {
                    search.selected = search.selected.saturating_sub(1);
                }
                (KeyCode::Down, _, _) if search.visible != 0 => {
                    search.selected =
                        (search.selected + 1).min(search.matches.len().saturating_sub(1));
                }
                (KeyCode::Backspace, _, KeyModifiers::NONE) => {
                    search.query.pop();
                    search.filter();
                }
                (KeyCode::Char(ch), _, KeyModifiers::NONE | KeyModifiers::SHIFT)
                    if !ch.is_control() =>
                {
                    search.query.push(ch);
                    search.filter();
                }
                _ => {}
            }
            return None;
        }
        if key.kind == KeyEventKind::Press
            && matches!(key.code, KeyCode::Char('p' | 'P' | 'з' | 'З'))
            && matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT)
            && let Some(section) = section
        {
            let mut commands = Vec::new();
            extend(&mut commands);
            add_section_commands(section, &mut commands);
            if has_pipe {
                commands.push(Command::letter("Открыть отладочный канал", "d", 'd'));
            }
            self.0 = Some(Search {
                matches: commands.clone(),
                commands,
                query: String::new(),
                selected: 0,
                offset: 0,
                visible: 0,
            });
            return None;
        }
        Some(Action::Key(key))
    }

    pub(super) fn render(&mut self, frame: &mut Frame<'_>, area: Rect) {
        let Some(search) = &mut self.0 else { return };
        search.visible = 0;
        if area.is_empty() {
            return;
        }
        let top_margin = u16::from(area.height > 2);
        let height = area.height - top_margin;
        let width = area.width.min(76);
        let bordered = width >= 3 && height >= 4;
        let border = if bordered { 2 } else { 0 };
        let rows = (search.matches.len().clamp(1, 10) as u16).min(height - 1 - border);
        search.visible = usize::from(rows);
        let rect = Rect::new(
            area.x + (area.width - width) / 2,
            area.y + top_margin,
            width,
            rows + 1 + border,
        );
        frame.render_widget(Clear, rect);
        let body = if bordered {
            let block = popup_block().title(" Палитра команд ");
            let inner = block.inner(rect);
            frame.render_widget(block, rect);
            inner
        } else {
            rect
        };
        let mut body_rows = body.rows();
        if let Some(row) = body_rows.next() {
            let query = Line::raw(format!("> {}", search.query));
            let width = query.width();
            let cursor = width.min(usize::from(row.width - 1));
            let scroll = width - cursor;
            frame.render_widget(
                Paragraph::new(query).scroll((0, u16::try_from(scroll).unwrap_or(u16::MAX))),
                row,
            );
            frame.set_cursor_position(Position::new(row.x + cursor as u16, row.y));
        }
        if search.matches.is_empty() {
            if let Some(row) = body_rows.next() {
                frame.render_widget(Line::styled("Нет команд", Color::DarkGray), row);
            }
            return;
        }
        let visible = search.visible;
        if visible == 0 {
            return;
        }
        search.offset = search
            .offset
            .min(search.selected)
            .min(search.matches.len().saturating_sub(visible))
            .max(search.selected.saturating_sub(visible - 1));
        for ((index, command), row) in search
            .matches
            .iter()
            .enumerate()
            .skip(search.offset)
            .zip(body_rows)
        {
            let selected = index == search.selected;
            if selected {
                frame.render_widget(Paragraph::new("").style(SELECTION_STYLE), row);
            }
            let shortcut = Span::styled(command.shortcut, Color::Gray);
            let shortcut_width = shortcut.width();
            let width = usize::from(row.width);
            let label = format!(
                "{} {}",
                if selected { "›" } else { " " },
                command.description
            );
            let has_shortcut = shortcut_width > 0 && width >= shortcut_width + 5;
            let label_width = if has_shortcut {
                width - shortcut_width - 2
            } else {
                width
            };
            frame.render_widget(Line::raw(clip_menu_label(&label, label_width)), row);
            if has_shortcut {
                let shortcut_area = Rect {
                    width: row.width - 1,
                    ..row
                };
                frame.render_widget(
                    Line::from(shortcut).alignment(Alignment::Right),
                    shortcut_area,
                );
            }
        }
    }
}

impl Search {
    fn filter(&mut self) {
        let query = self.query.to_lowercase();
        self.matches.clear();
        self.matches
            .extend(self.commands.iter().copied().filter(|command| {
                let description = command.description.to_lowercase();
                query
                    .split_whitespace()
                    .all(|word| description.contains(word) || command.shortcut.contains(word))
            }));
        self.selected = 0;
        self.offset = 0;
    }
}

fn add_section_commands(section: Section, commands: &mut Vec<Command>) {
    use KeyCode::{Down, End, Enter, Esc, Home, Left, PageDown, PageUp, Right, Up};
    use Section::*;

    let key = Command::key;
    let letter = Command::letter;
    if matches!(
        section,
        Classes
            | Views
            | Records
            | RecordInfo
            | ColumnSums
            | ColumnStatistics
            | BackwardReferences
            | History
            | Filter
    ) {
        commands.push(letter("Копирование значения", "y", 'y'));
    }
    match section {
        History | RecordInfo | Value | Count | Commands | Help => {
            commands.extend([
                key("Прокрутить вниз", "↓", Down),
                key("Прокрутить вверх", "↑", Up),
            ]);
            if matches!(section, History | RecordInfo | Commands) {
                commands.extend([
                    key("Перейти вправо", "→", Right),
                    key("Перейти влево", "←", Left),
                ]);
            }
            if section == Help {
                commands.extend([
                    key("Перейти к началу справки", "home", Home),
                    key("Перейти к концу справки", "end", End),
                    key("Прокрутить на страницу вниз", "pagedown", PageDown),
                    key("Прокрутить на страницу вверх", "pageup", PageUp),
                    key("Закрыть справку", "esc", Esc),
                ]);
            } else {
                commands.push(key("Закрыть окно", "esc", Esc));
            }
        }
        Menu => commands.extend([
            key("Подтвердить выбор", "enter", Enter),
            key("Перейти к первому пункту", "home", Home),
            key("Перейти к последнему пункту", "end", End),
            key("Вернуться к фильтру", "esc", Esc),
        ]),
        Export => commands.extend([
            key("Начать экспорт", "enter", Enter),
            key("Следующий формат файла", "→", Right),
            key("Предыдущий формат файла", "←", Left),
            key("Перейти к следующему полю", "tab", KeyCode::Tab),
            key("Отменить экспорт", "esc", Esc),
        ]),
        Overwrite => commands.extend([
            letter("Заменить существующий файл", "y", 'y'),
            key("Вернуться к выбору пути", "esc", Esc),
        ]),
        File => commands.extend([
            key("Выполнить выбранное действие", "enter", Enter),
            key("Переключить просмотр и сохранение", "tab", KeyCode::Tab),
            key("Закрыть окно файла", "esc", Esc),
        ]),
        Loading => commands.push(key("Открыть окно отмены запроса", "esc", Esc)),
        Cancel => commands.extend([
            key("Отменить запрос", "enter", Enter),
            key("Продолжить загрузку", "esc", Esc),
        ]),
        _ => {}
    }
    if !matches!(section, Help) {
        commands.push(letter("Открыть справку", "h", 'h'));
    }
    if !matches!(section, Classes | Help | Cancelling) {
        commands.push(Command::event(
            "Запросить выход из приложения",
            "ctrl+c",
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
        ));
    }
}

#[cfg(test)]
mod tests {
    use ratatui::{Terminal, backend::TestBackend};

    use super::*;

    #[test]
    fn palette_routes_copy_for_an_inspected_record() {
        let mut terminal = Terminal::new(TestBackend::new(80, 12)).unwrap();
        let mut palette = Palette::default();
        let section = Some(Section::RecordInfo);
        palette.route(
            KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE),
            section,
            false,
            |_| {},
        );
        palette.paste("копирование значения");
        terminal
            .draw(|frame| palette.render(frame, frame.area()))
            .unwrap();
        assert!(matches!(
            palette.route(
                KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                section,
                false,
                |_| {},
            ),
            Some(Action::Key(key)) if key.code == KeyCode::Char('y')
        ));
    }

    #[test]
    fn palette_starts_on_the_second_row() {
        let mut terminal = Terminal::new(TestBackend::new(80, 8)).unwrap();
        let mut palette = Palette::default();
        palette.route(
            KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE),
            Some(Section::Classes),
            false,
            |_| {},
        );
        terminal
            .draw(|frame| {
                let area = frame.area();
                frame.render_widget(
                    Line::raw("Верхняя строка").centered(),
                    Rect { height: 1, ..area },
                );
                palette.render(frame, area);
            })
            .unwrap();

        let buffer = terminal.backend().buffer();
        let row = |y| (0..80).map(|x| buffer[(x, y)].symbol()).collect::<String>();
        assert!(row(0).contains("Верхняя строка"));
        assert!(row(1).contains("Палитра команд"));
    }
}
