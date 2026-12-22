use std::borrow::Cow;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, Paragraph},
};

use super::{back_key, count_key, menu_block, refresh_key};
use crate::names::single_line;

#[derive(Default)]
pub(super) struct KeyRepeats {
    help_down: bool,
    info_down: bool,
    count_down: bool,
    filter_down: bool,
    filter_add_down: bool,
    filter_actions_down: [bool; 4],
    enter_down: bool,
    tab_down: bool,
    space_down: bool,
    escape_down: bool,
    refresh_down: bool,
    overwrite_down: bool,
    quit_down: bool,
    pipe_down: bool,
    interrupt_c_down: bool,
    interrupt_d_down: bool,
}

impl KeyRepeats {
    // Crossterm's Windows backend reports repeated key-downs as fresh presses.
    pub(super) fn normalize(&mut self, input: Event) -> Event {
        let Event::Key(mut key) = input else {
            if matches!(input, Event::FocusLost) {
                *self = Self::default();
            }
            return input;
        };
        let down = match key.code {
            KeyCode::Char('h' | 'H' | 'р' | 'Р') => &mut self.help_down,
            KeyCode::Char('i' | 'I' | 'ш' | 'Ш') => &mut self.info_down,
            KeyCode::Char('n' | 'N' | 'т' | 'Т') => &mut self.count_down,
            KeyCode::Char('f' | 'F' | 'а' | 'А') => &mut self.filter_down,
            KeyCode::Char('a' | 'A' | 'ф' | 'Ф') => &mut self.filter_add_down,
            KeyCode::F(number @ 2..=5) => &mut self.filter_actions_down[usize::from(number - 2)],
            KeyCode::Enter => &mut self.enter_down,
            KeyCode::Tab => &mut self.tab_down,
            KeyCode::Char(' ') => &mut self.space_down,
            KeyCode::Esc => &mut self.escape_down,
            KeyCode::Char('r' | 'R' | 'к' | 'К')
                if refresh_key(key) || key.kind == KeyEventKind::Release =>
            {
                &mut self.refresh_down
            }
            KeyCode::Char('y' | 'Y' | 'н' | 'Н' | 'д' | 'Д') => &mut self.overwrite_down,
            KeyCode::Char('q' | 'Q' | 'й' | 'Й') => &mut self.quit_down,
            KeyCode::Char('p' | 'P' | 'з' | 'З') => &mut self.pipe_down,
            KeyCode::Char('c' | 'C' | 'с' | 'С') => &mut self.interrupt_c_down,
            KeyCode::Char('d' | 'D' | 'в' | 'В') => &mut self.interrupt_d_down,
            _ => return input,
        };
        match key.kind {
            KeyEventKind::Press => {
                if *down {
                    key.kind = KeyEventKind::Repeat;
                }
                *down = true;
            }
            KeyEventKind::Release => *down = false,
            KeyEventKind::Repeat => {}
        }
        Event::Key(key)
    }
}

pub(super) enum Page {
    Classes,
    Views,
    Records,
    RecordInfo,
    Filter,
}

const MENU: &[&str] = &[
    "1 — Все справочники (первая страница)",
    "2 — Справочники без группы (первая страница)",
    "1–9 — Выбрать пункт меню вне ввода запроса",
    "→ — Следующая страница групп",
    "← — Предыдущая страница групп",
];
const SEARCH: &[&str] = &[
    "/ — Ввести поисковый запрос",
    "Backspace — Удалить символ в запросе",
    "Esc (в поиске) — Сбросить фильтр",
];
const COMMON: &[&str] = &[
    "h — Открыть справку",
    "h, Esc или q — Закрыть справку",
    "p — Открыть отладочный канал",
];

impl Page {
    fn shortcuts(&self) -> impl Iterator<Item = &'static str> {
        let sections: &[&[&str]] = match self {
            Self::Classes => &[
                &[
                    "↑/↓ — Выбрать класс",
                    "Enter — Открыть список представлений",
                    "f — Фильтр для представления по умолчанию",
                    "i — Инспектор справочников",
                ],
                MENU,
                SEARCH,
                &[
                    "Esc — Сбросить фильтр",
                    "q — Выйти из приложения (нажать дважды)",
                ],
            ],
            Self::Views => &[
                &[
                    "↑/↓ — Выбрать представление",
                    "Enter — Открыть записи",
                    "f — Задать фильтр и открыть записи",
                    "i — Инспектор представлений",
                ],
                SEARCH,
                &["Esc или q — Вернуться к списку справочников"],
            ],
            Self::Records => &[&[
                "Tab — Переключить режим: строки / заголовки колонок",
                "↑/↓ (строки) — Перейти к записи",
                "←/→ (строки) — Перейти к ячейке",
                "←/→ (колонки) — Перейти к заголовку",
                "Space — Включить или завершить выделение и снятие отметок",
                "Стрелки добавляют отметки или снимают их, если начальная позиция была отмечена",
                "Два нажатия без движения — Отметить или снять отметку с одной позиции",
                "Колонки нумеруются по порядку отметки",
                "Enter (строки) — Открыть ссылку, коллекцию, файл или значение",
                "i — Инспектор колонок",
                "f — Фильтр по колонкам",
                "e — Экспортировать записи",
                "n — Количество записей",
                "/ или . — Поиск по видимым полям загруженных записей",
                "Backspace — Удалить символ в запросе",
                "Enter (в поиске) — Перевести фокус на таблицу",
                "Esc (при активном поиске) — Сбросить поиск",
                "Esc или q — Снять все отметки или, если их нет, вернуться назад",
                "Если терминал не различает автоповтор, нажимайте Space, Esc и q коротко",
            ]],
            Self::RecordInfo => &[&[
                "i, Esc или q — Закрыть инспектор",
                "↑/↓ — Прокрутка строк · ←/→ — Прокрутка колонок",
            ]],
            Self::Filter => &[&[
                "↑/↓/←/→ — Перейти к ячейке",
                "Enter — Изменить значение, выбрать сравнение или раскрыть имя",
                "Enter или Space — Переключить «Учитывать регистр» для STRING и MEMO",
                "↑/↓, Enter — Выбрать пункт в меню",
                "a — Добавить ИЛИ и сразу начать ввод · Enter на + — Добавить ИЛИ",
                "d — Удалить последнее ИЛИ · c / с — Очистить текущую колонку",
                "Delete — Удалить выбранное значение",
                "r — Сбросить все колонки",
                "f — Применить фильтр",
                "e / у — Показать команды для TUI и CLI",
                "Esc — Вернуться из редактирования к фильтру",
                "Esc или q (в таблице) — Выйти без применения",
            ]],
        };
        let refresh =
            (!matches!(self, Self::RecordInfo | Self::Filter)).then_some("r - Обновить данные");
        sections
            .iter()
            .copied()
            .flatten()
            .copied()
            .chain(refresh)
            .chain(COMMON.iter().copied())
    }
}

enum Content<'a> {
    Shortcuts(Page),
    Value {
        title: Cow<'a, str>,
        value: Cow<'a, str>,
    },
    Count(&'a str),
    Commands(String),
}

pub(super) struct Popup<'a> {
    content: Content<'a>,
    scroll: usize,
    horizontal: u16,
}

impl<'a> Popup<'a> {
    pub(super) fn new(page: Page) -> Self {
        Self {
            content: Content::Shortcuts(page),
            scroll: 0,
            horizontal: 0,
        }
    }

    pub(super) fn value(title: impl Into<Cow<'a, str>>, value: impl Into<Cow<'a, str>>) -> Self {
        Self {
            content: Content::Value {
                title: title.into(),
                value: value.into(),
            },
            scroll: 0,
            horizontal: 0,
        }
    }

    pub(super) fn count(message: &'a str) -> Self {
        Self {
            content: Content::Count(message),
            scroll: 0,
            horizontal: 0,
        }
    }

    pub(super) fn commands(commands: String) -> Self {
        Self {
            content: Content::Commands(commands),
            scroll: 0,
            horizontal: 0,
        }
    }

    pub(super) fn opens(key: KeyEvent) -> bool {
        key.kind == KeyEventKind::Press
            && matches!(
                (key.code, key.modifiers),
                (KeyCode::Char('h' | 'р'), KeyModifiers::NONE)
                    | (
                        KeyCode::Char('H' | 'Р'),
                        KeyModifiers::NONE | KeyModifiers::SHIFT
                    )
            )
    }

    pub(super) fn handle_key(&mut self, key: KeyEvent) -> bool {
        if back_key(key)
            || (matches!(self.content, Content::Shortcuts(_)) && Self::opens(key))
            || (matches!(self.content, Content::Count(_)) && count_key(key))
            || (matches!(
                self.content,
                Content::Value { .. } | Content::Count(_) | Content::Commands(_)
            ) && key.kind == KeyEventKind::Press
                && key.modifiers == KeyModifiers::NONE
                && key.code == KeyCode::Enter)
        {
            return true;
        }
        match key.code {
            KeyCode::Up => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::Down => self.scroll = self.scroll.saturating_add(1),
            KeyCode::Left => self.horizontal = self.horizontal.saturating_sub(8),
            KeyCode::Right => self.horizontal = self.horizontal.saturating_add(8),
            _ => {}
        }
        false
    }

    pub(super) fn render(&mut self, frame: &mut Frame<'_>, area: Rect) {
        if area.is_empty() {
            return;
        }

        const SHORTCUTS_TITLE: &str = " Горячие клавиши ";
        let width = match &self.content {
            Content::Shortcuts(page) => {
                let content_width = page
                    .shortcuts()
                    .map(|shortcut| Span::raw(shortcut).width())
                    .fold(Span::raw(SHORTCUTS_TITLE).width(), usize::max);
                (content_width + 2).min(64).min(usize::from(area.width)) as u16
            }
            Content::Commands(_) => area.width,
            _ => area.width.min(64),
        };
        let bordered = area.height >= 3 && width >= 3;
        let border = if bordered { 2 } else { 0 };
        let (title, lines) = match &self.content {
            Content::Shortcuts(page) => (
                Line::raw(SHORTCUTS_TITLE),
                wrap_shortcuts(page.shortcuts(), width - border),
            ),
            Content::Value { title, value } => (
                Line::raw(format!(" {} ", single_line(title))),
                wrap_value(value, width - border),
            ),
            Content::Count(message) => (
                Line::raw(" Подсчёт записей "),
                wrap_value(message, width - border),
            ),
            Content::Commands(commands) => (
                Line::raw(" Команды для представления "),
                commands.split('\n').map(Line::raw).collect(),
            ),
        };
        let visible = lines.len().min(usize::from(area.height - border));
        let height = visible as u16 + border;
        let popup = Rect::new(
            area.x + (area.width - width) / 2,
            area.y + (area.height - height) / 2,
            width,
            height,
        );

        frame.render_widget(Clear, popup);
        let max_scroll = lines.len().saturating_sub(visible);
        self.scroll = self.scroll.min(max_scroll);
        let max_horizontal = lines
            .iter()
            .map(Line::width)
            .max()
            .unwrap_or_default()
            .saturating_sub(usize::from(width - border));
        self.horizontal = self
            .horizontal
            .min(u16::try_from(max_horizontal).unwrap_or(u16::MAX));
        let paragraph = Paragraph::new(
            lines
                .into_iter()
                .skip(self.scroll)
                .take(visible)
                .collect::<Vec<_>>(),
        )
        .scroll((0, self.horizontal));
        if bordered {
            let mut block = if matches!(self.content, Content::Shortcuts(_)) {
                menu_block(Borders::ALL, BorderType::Thick)
            } else {
                Block::bordered()
            }
            .title(title);
            if max_horizontal > 0 {
                block = block.title_bottom(" ←/→ — прокрутка команд ");
            } else if max_scroll > 0 {
                block = block.title_bottom(" ↑/↓ — прокрутка ");
            }
            frame.render_widget(paragraph.block(block), popup);
        } else {
            frame.render_widget(paragraph, popup);
        }
    }
}

fn wrap_value(value: &str, width: u16) -> Vec<Line<'_>> {
    let width = usize::from(width);
    let mut lines = Vec::new();
    // Unlike str::lines(), split also keeps an empty final line.
    for source_line in value.split('\n') {
        let span = Span::raw(single_line(
            source_line.strip_suffix('\r').unwrap_or(source_line),
        ));
        if span.width() <= width {
            lines.push(Line::from(span));
            continue;
        }

        let mut line = String::new();
        let mut used = 0;
        for grapheme in span.styled_graphemes(Style::default()) {
            let columns = Span::raw(grapheme.symbol).width();
            if used > 0 && used + columns > width {
                lines.push(Line::raw(std::mem::take(&mut line)));
                used = 0;
            }
            line.push_str(grapheme.symbol);
            used += columns;
        }
        lines.push(Line::raw(line));
    }
    lines
}

fn wrap_shortcuts(shortcuts: impl Iterator<Item = &'static str>, width: u16) -> Vec<Line<'static>> {
    let width = usize::from(width);
    let mut lines = Vec::new();
    for shortcut in shortcuts {
        if Span::raw(shortcut).width() <= width {
            lines.push(Line::raw(shortcut));
            continue;
        }
        let mut line = String::new();
        let mut used = 0;
        for word in shortcut.split_whitespace() {
            let span = Span::raw(word);
            if used > 0 && used + 1 + span.width() > width {
                lines.push(Line::raw(std::mem::take(&mut line)));
                used = 0;
            }
            if used > 0 {
                line.push(' ');
                used += 1;
            }
            for grapheme in span.styled_graphemes(Style::default()) {
                let columns = Span::raw(grapheme.symbol).width();
                if used > 0 && used + columns > width {
                    lines.push(Line::raw(std::mem::take(&mut line)));
                    used = 0;
                }
                line.push_str(grapheme.symbol);
                used += columns;
            }
        }
        lines.push(Line::raw(line));
    }
    lines
}
