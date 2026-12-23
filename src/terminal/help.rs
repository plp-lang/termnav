use std::borrow::Cow;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::{Clear, Paragraph},
};

use super::{back_key, count_key, popup_block, refresh_key};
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
    palette_down: bool,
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
            KeyCode::Char('p' | 'P' | 'з' | 'З') => &mut self.palette_down,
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

mod guide;
pub(super) use guide::{Guide, Section, route};

enum Content<'a> {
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

    pub(super) fn section(&self) -> Section {
        match self.content {
            Content::Value { .. } => Section::Value,
            Content::Commands(_) => Section::Commands,
            Content::Count(_) => Section::Count,
        }
    }

    pub(super) fn handle_key(&mut self, key: KeyEvent) -> bool {
        if back_key(key)
            || (matches!(self.content, Content::Count(_)) && count_key(key))
            || (key.kind == KeyEventKind::Press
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
}

fn opens(key: KeyEvent) -> bool {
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

impl Popup<'_> {
    pub(super) fn render(&mut self, frame: &mut Frame<'_>, area: Rect) {
        if area.is_empty() {
            return;
        }

        let width = match &self.content {
            Content::Commands(_) => area.width,
            _ => area.width.min(64),
        };
        let bordered = area.height >= 3 && width >= 3;
        let border = if bordered { 2 } else { 0 };
        let (title, lines) = match &self.content {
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
            frame.render_widget(paragraph.block(popup_block().title(title)), popup);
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
