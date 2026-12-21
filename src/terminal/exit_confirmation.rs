use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    layout::Rect,
    style::Modifier,
    text::Line,
    widgets::{BorderType, Borders, Clear, Paragraph, Wrap},
};

use super::{menu_block, q_key};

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
        if area.is_empty() {
            return;
        }
        let Some(key) = self.pending else {
            return;
        };
        let KeyCode::Char(ch) = key.code else {
            return;
        };
        let shortcut = match key.modifiers {
            KeyModifiers::CONTROL => format!("Ctrl+{}", ch.to_uppercase()),
            KeyModifiers::SHIFT => format!("Shift+{ch}"),
            _ => ch.to_string(),
        };

        render_confirmation(
            frame,
            area,
            " Выход ",
            Line::raw(format!("Повторите {shortcut} для выхода")),
            "Esc — отмена",
        );
    }
}

pub(super) fn render_confirmation(
    frame: &mut Frame<'_>,
    area: Rect,
    title: &str,
    prompt: Line<'_>,
    controls: &str,
) {
    if area.is_empty() {
        return;
    }
    let width = area.width.min(48);
    let text_width = prompt.width().max(Line::raw(controls).width());
    let bordered = usize::from(width) >= text_width + 2 && area.height >= 4;
    let height = if bordered || usize::from(width) < text_width {
        4
    } else {
        2
    };
    let height = height.min(area.height);
    let popup = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );
    let mut message = Paragraph::new(vec![prompt, Line::raw(controls)]).wrap(Wrap { trim: true });
    if bordered {
        message = message.block(
            menu_block(Borders::ALL, BorderType::Plain).title(Line::styled(title, Modifier::BOLD)),
        );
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
