use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Frame, layout::Rect, text::Span, widgets::Paragraph};

pub(super) fn edit(path: &mut String, cursor: &mut usize, key: KeyEvent) -> bool {
    let prev = path[..*cursor].char_indices().next_back().map(|(i, _)| i);
    let next = path[*cursor..]
        .chars()
        .next()
        .map(|ch| *cursor + ch.len_utf8());
    match (key.code, key.modifiers) {
        (KeyCode::Home, _) => *cursor = 0,
        (KeyCode::End, _) => *cursor = path.len(),
        (KeyCode::Left, _) => *cursor = prev.unwrap_or(*cursor),
        (KeyCode::Right, _) => *cursor = next.unwrap_or(*cursor),
        (KeyCode::Backspace, _) if let Some(prev) = prev => {
            path.drain(prev..*cursor);
            *cursor = prev;
            return true;
        }
        (KeyCode::Delete, _) if let Some(next) = next => {
            path.drain(*cursor..next);
            return true;
        }
        (KeyCode::Char('u' | 'г'), KeyModifiers::CONTROL) => {
            path.clear();
            *cursor = 0;
            return true;
        }
        (KeyCode::Char(ch), modifiers)
            if !ch.is_control()
                && (matches!(modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT)
                    // Windows console key events can report AltGr as Ctrl+Alt.
                    || cfg!(windows)
                        && modifiers.difference(KeyModifiers::SHIFT)
                            == KeyModifiers::CONTROL | KeyModifiers::ALT) =>
        {
            path.insert(*cursor, ch);
            *cursor += ch.len_utf8();
            return true;
        }
        _ => {}
    }
    false
}

pub(super) fn render(frame: &mut Frame<'_>, area: Rect, path: &str, cursor: usize, focused: bool) {
    if area.is_empty() {
        return;
    }
    let cursor_column = Span::raw(&path[..cursor]).width();
    let scroll = cursor_column.saturating_sub(usize::from(area.width - 1));
    frame.render_widget(
        Paragraph::new(path).scroll((0, u16::try_from(scroll).unwrap_or(u16::MAX))),
        area,
    );
    if focused {
        frame.set_cursor_position((area.x + (cursor_column - scroll) as u16, area.y));
    }
}
