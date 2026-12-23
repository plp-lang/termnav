use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    layout::Rect,
    style::Modifier,
    text::Line,
    widgets::{Clear, Paragraph, Wrap},
};

use super::{palette::Command, popup_block, q_key};

#[derive(Debug, Default)]
pub(super) struct ExitConfirmation {
    pending: Option<KeyEvent>,
}

#[derive(Debug)]
pub(super) enum KeyAction {
    Pass,
    Handled,
    Quit,
    Interrupt,
}

impl ExitConfirmation {
    pub(super) fn is_open(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) fn palette_command(&self) -> Option<Command> {
        let key = self.pending?;
        let shortcut = match key.code {
            KeyCode::Char('c' | 'C' | 'с' | 'С') => "ctrl+c",
            KeyCode::Char('d' | 'D' | 'в' | 'В') => "ctrl+d",
            _ => "q",
        };
        Some(Command::event("Подтвердить выход", shortcut, key))
    }

    pub(super) fn handle_key(&mut self, key: KeyEvent, quit_enabled: bool) -> KeyAction {
        if let Some(pending) = self.pending {
            if key.kind != KeyEventKind::Press {
                return KeyAction::Handled;
            }
            if key.code == KeyCode::Esc {
                self.pending = None;
            } else if (key.code, key.modifiers) == (pending.code, pending.modifiers) {
                return if interrupt_key(key) {
                    KeyAction::Interrupt
                } else {
                    KeyAction::Quit
                };
            }
            return KeyAction::Handled;
        }

        if interrupt_key(key) || (quit_enabled && q_key(key)) {
            if key.kind == KeyEventKind::Press {
                self.pending = Some(key);
            }
            KeyAction::Handled
        } else {
            KeyAction::Pass
        }
    }

    pub(super) fn render(&self, frame: &mut Frame<'_>, area: Rect) {
        if self.is_open() {
            render_confirmation(frame, area, " Выход ", Line::raw("Выйти?"));
        }
    }
}

pub(super) fn render_confirmation(
    frame: &mut Frame<'_>,
    area: Rect,
    title: &str,
    prompt: Line<'_>,
) {
    if area.is_empty() {
        return;
    }
    let width = area.width.min(48);
    let bordered = width >= 3 && area.height >= 3;
    let border = if bordered { 2 } else { 0 };
    let text_height = if prompt.width() <= usize::from(width - border) {
        1
    } else {
        2
    };
    let height = (text_height + border).min(area.height);
    let popup = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );
    let mut message = Paragraph::new(prompt).wrap(Wrap { trim: true });
    if bordered {
        message = message.block(popup_block().title(Line::styled(title, Modifier::BOLD)));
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
