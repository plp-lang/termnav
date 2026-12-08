use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    layout::Rect,
    style::Modifier,
    text::Line,
    widgets::{Block, Clear, Paragraph, Wrap},
};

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

        if interrupt_key(key) || (quit_enabled && quit_key(key)) {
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

        let prompt = Line::raw(format!("Повторите {shortcut} для выхода"));
        let width = area.width.min(48);
        let bordered = usize::from(width) >= prompt.width() + 2 && area.height >= 4;
        let height = if bordered || usize::from(width) < prompt.width() {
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
        let mut message =
            Paragraph::new(vec![prompt, Line::raw("Esc — отмена")]).wrap(Wrap { trim: true });
        if bordered {
            message = message.block(
                Block::bordered()
                    .title(" Выход ")
                    .title_style(Modifier::BOLD),
            );
        }
        frame.render_widget(Clear, popup);
        frame.render_widget(message, popup);
    }
}

fn quit_key(key: KeyEvent) -> bool {
    // Some terminals report uppercase input from Caps Lock as Shift.
    matches!(
        (key.code, key.modifiers),
        (KeyCode::Char('q' | 'й'), KeyModifiers::NONE)
            | (
                KeyCode::Char('Q' | 'Й'),
                KeyModifiers::NONE | KeyModifiers::SHIFT
            )
    )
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
