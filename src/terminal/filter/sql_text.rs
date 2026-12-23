use crossterm::event::KeyCode;
use ratatui::{
    Frame,
    layout::Rect,
    text::Line,
    widgets::{Borders, Paragraph},
};

use super::{cursor_text, data_block, edit_text, menu_border_type, single_line};

#[derive(Default)]
pub(super) struct SqlText {
    pub(super) value: String,
    cursor: usize,
    top: usize,
}

impl SqlText {
    pub(super) fn paste(&mut self, text: &str) {
        let mut text = text.replace("\r\n", "\n").replace('\r', "\n");
        text.retain(|ch| matches!(ch, '\n' | '\t') || !ch.is_control());
        self.value.insert_str(self.cursor, &text);
        self.cursor += text.len();
    }

    pub(super) fn handle_key(&mut self, code: KeyCode) -> bool {
        match code {
            KeyCode::Enter => {
                self.value.insert(self.cursor, '\n');
                self.cursor += 1;
            }
            KeyCode::F(3) => *self = Self::default(),
            KeyCode::Char(ch) if !ch.is_control() => {
                edit_text(&mut self.value, &mut self.cursor, code);
            }
            KeyCode::Backspace | KeyCode::Delete => {
                edit_text(&mut self.value, &mut self.cursor, code);
            }
            KeyCode::Left | KeyCode::Right => {
                edit_text(&mut self.value, &mut self.cursor, code);
                return false;
            }
            KeyCode::Up | KeyCode::Down | KeyCode::Home | KeyCode::End => {
                let start = self.value[..self.cursor].rfind('\n').map_or(0, |i| i + 1);
                let end = self.value[self.cursor..]
                    .find('\n')
                    .map_or(self.value.len(), |i| self.cursor + i);
                let target = match code {
                    KeyCode::Home => {
                        self.cursor = start;
                        return false;
                    }
                    KeyCode::End => {
                        self.cursor = end;
                        return false;
                    }
                    KeyCode::Up if start > 0 => {
                        let end = start - 1;
                        let start = self.value[..end].rfind('\n').map_or(0, |i| i + 1);
                        start..end
                    }
                    KeyCode::Down if end < self.value.len() => {
                        let start = end + 1;
                        let end = self.value[start..]
                            .find('\n')
                            .map_or(self.value.len(), |i| start + i);
                        start..end
                    }
                    _ => return false,
                };
                let column = self.value[start..self.cursor].chars().count();
                self.cursor = self.value[target.clone()]
                    .char_indices()
                    .nth(column)
                    .map_or(target.end, |(i, _)| target.start + i);
                return false;
            }
            _ => return false,
        }
        true
    }

    pub(super) fn render(&mut self, frame: &mut Frame, area: Rect, label: &str, focused: bool) {
        if area.is_empty() {
            return;
        }
        let (mut block, borders) = data_block(area, 1, menu_border_type(focused));
        if borders.contains(Borders::TOP) {
            block = block.title(format!(" {label} "));
        }
        let mut body = block.inner(area);
        frame.render_widget(block, area);
        if !borders.contains(Borders::TOP) {
            let label = format!("{label}: ");
            let width = (label.len() as u16).min(body.width.saturating_sub(1));
            frame.render_widget(Paragraph::new(label), Rect { width, ..body });
            body.x += width;
            body.width -= width;
        }
        if body.is_empty() {
            return;
        }
        let before = &self.value[..self.cursor];
        let row = before.bytes().filter(|&byte| byte == b'\n').count();
        let column = before.rsplit('\n').next().map_or(0, str::len);
        let height = usize::from(body.height);
        self.top = self.top.clamp((row + 1).saturating_sub(height), row);
        let lines: Vec<_> = self
            .value
            .split('\n')
            .enumerate()
            .skip(self.top)
            .take(height)
            .map(|(index, line)| {
                if index == row && focused {
                    Line::raw(cursor_text(line, column, body.width))
                } else {
                    Line::raw(single_line(line))
                }
            })
            .collect();
        frame.render_widget(Paragraph::new(lines), body);
    }
}
