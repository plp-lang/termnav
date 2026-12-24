use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    layout::Rect,
    style::Modifier,
    text::{Line, Span},
    widgets::{Clear, Paragraph, Wrap},
};

use super::{popup_block, q_key};

#[derive(Debug, Default)]
pub(super) struct ExitConfirmation {
    dialog: Option<Dialog>,
}

#[derive(Debug)]
struct Dialog {
    selected: Button,
    confirmed: KeyAction,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Button {
    Quit,
    Cancel,
}

#[derive(Clone, Copy, Debug)]
pub(super) enum KeyAction {
    Pass,
    Handled,
    Quit,
    Interrupt,
}

impl ExitConfirmation {
    pub(super) fn is_open(&self) -> bool {
        self.dialog.is_some()
    }

    pub(super) fn handle_key(&mut self, key: KeyEvent, quit_enabled: bool) -> KeyAction {
        if let Some(dialog) = &mut self.dialog {
            if key.kind != KeyEventKind::Press {
                return KeyAction::Handled;
            }
            match (key.code, key.modifiers) {
                _ if q_key(key) => return dialog.confirmed,
                (KeyCode::Enter, KeyModifiers::NONE) if dialog.selected == Button::Quit => {
                    return dialog.confirmed;
                }
                (KeyCode::Esc | KeyCode::Enter, KeyModifiers::NONE) => self.dialog = None,
                (KeyCode::Left | KeyCode::Up, KeyModifiers::NONE) => dialog.selected = Button::Quit,
                (KeyCode::Right | KeyCode::Down, KeyModifiers::NONE) => {
                    dialog.selected = Button::Cancel;
                }
                _ => {}
            }
            return KeyAction::Handled;
        }

        let confirmed = if interrupt_key(key) {
            KeyAction::Interrupt
        } else if quit_enabled && q_key(key) {
            KeyAction::Quit
        } else {
            return KeyAction::Pass;
        };
        if key.kind == KeyEventKind::Press {
            self.dialog = Some(Dialog {
                selected: Button::Cancel,
                confirmed,
            });
        }
        KeyAction::Handled
    }

    pub(super) fn render(&self, frame: &mut Frame<'_>, area: Rect) {
        if let Some(dialog) = &self.dialog {
            render_popup(
                frame,
                area,
                " Выход ",
                Line::raw("Выйти?"),
                Some(dialog.selected),
            );
        }
    }
}

pub(super) fn render_confirmation(
    frame: &mut Frame<'_>,
    area: Rect,
    title: &str,
    prompt: Line<'_>,
) {
    render_popup(frame, area, title, prompt, None);
}

fn render_popup(
    frame: &mut Frame<'_>,
    area: Rect,
    title: &str,
    prompt: Line<'_>,
    selected: Option<Button>,
) {
    if area.is_empty() {
        return;
    }
    let width = area.width.min(48);
    let bordered = if selected.is_some() {
        width >= 12 && area.height >= 4
    } else {
        width >= 3 && area.height >= 3
    };
    let border = if bordered { 2 } else { 0 };
    let inner_width = usize::from(width - border);
    let text_height = if prompt.width() <= inner_width { 1 } else { 2 };
    let single_row = area.height == 1;
    let inline_width = if single_row { prompt.width() + 2 } else { 0 };
    let mut lines = vec![prompt];
    if let Some(selected) = selected {
        let button = |label, action| {
            Span::styled(
                label,
                if selected == action {
                    Modifier::REVERSED | Modifier::BOLD
                } else {
                    Modifier::empty()
                },
            )
        };
        let mut quit = button(" Выйти (q) ", Button::Quit);
        let mut cancel = button(" Отмена (Esc) ", Button::Cancel);
        if inline_width + quit.width() + cancel.width() + 2 > inner_width {
            quit = button("[q]", Button::Quit);
            cancel = button("[Esc]", Button::Cancel);
        }
        let buttons_width = quit.width() + cancel.width() + 2;
        if single_row {
            if inline_width + buttons_width <= inner_width {
                lines[0]
                    .spans
                    .extend([Span::raw("  "), quit, Span::raw("  "), cancel]);
            }
        } else if buttons_width > inner_width && area.height - border >= 3 {
            lines.extend([Line::from(quit), Line::from(cancel)]);
        } else {
            lines.push(Line::from(vec![quit, Span::raw("  "), cancel]));
        }
    }
    let height = (text_height + (lines.len() - 1) as u16 + border).min(area.height);
    let popup = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );
    let mut message = Paragraph::new(lines).wrap(Wrap { trim: true });
    let mut title = Line::styled(title, Modifier::BOLD);
    if selected.is_some() {
        message = message.centered();
        title = title.centered();
    }
    if bordered {
        message = message.block(popup_block().title(title));
    }
    frame.render_widget(Clear, popup);
    frame.render_widget(message, popup);
}

fn interrupt_key(key: KeyEvent) -> bool {
    matches!(
        (key.code, key.modifiers),
        (
            KeyCode::Char('c' | 'C' | 'с' | 'С' | 'd' | 'D' | 'в' | 'В'),
            KeyModifiers::CONTROL
        )
    )
}
