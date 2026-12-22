use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph, Wrap},
};
use tempfile::NamedTempFile;

use super::SELECTION_STYLE;
use crate::{export::Format, names::single_line, view_records::ViewRecords};

const FORMATS: [Format; 3] = [Format::Tsv, Format::Csv, Format::Xlsx];
const LABELS: [&str; 3] = ["TSV", "CSV", "XLSX"];

#[derive(Debug)]
enum Focus {
    Format,
    Path,
    Count,
    ConfirmOverwrite(fs::Metadata),
}

#[derive(Debug)]
pub(super) enum Action {
    Continue,
    Cancel,
    Load(i64),
    Saved(PathBuf),
}

pub(super) struct Dialog {
    focus: Focus,
    selected_format: usize,
    path: String,
    cursor: usize,
    custom_path: bool,
    loaded_count: usize,
    count: String,
    rows: HashSet<usize>,
    columns: Vec<usize>,
    fresh: Option<ViewRecords>,
    error: Option<String>,
}

impl Dialog {
    pub(super) fn new(
        title: &str,
        loaded_count: usize,
        rows: HashSet<usize>,
        columns: Vec<usize>,
    ) -> Self {
        let stem: String = title
            .trim()
            .chars()
            .take(60)
            .map(|ch| {
                if ch.is_control() || r#"<>:"/\|?*"#.contains(ch) {
                    '_'
                } else {
                    ch
                }
            })
            .collect();
        let stem = stem.trim_end_matches([' ', '.']);
        let stem = if stem.is_empty() { "view" } else { stem };
        let date = chrono::Local::now().format("%Y%m%d");
        let path = format!("./{stem}_{date}.tsv");
        Self {
            focus: Focus::Format,
            selected_format: 0,
            cursor: path.len(),
            path,
            custom_path: false,
            loaded_count,
            count: loaded_count.to_string(),
            rows,
            columns,
            fresh: None,
            error: None,
        }
    }

    pub(super) fn opens(key: KeyEvent) -> bool {
        key.kind == KeyEventKind::Press
            && matches!(
                (key.code, key.modifiers),
                (KeyCode::Char('e' | 'у'), KeyModifiers::NONE)
                    | (
                        KeyCode::Char('E' | 'У'),
                        KeyModifiers::NONE | KeyModifiers::SHIFT
                    )
            )
    }

    pub(super) fn is_editing_input(&self) -> bool {
        matches!(self.focus, Focus::Path | Focus::Count)
    }

    pub(super) fn handle_key(&mut self, key: KeyEvent, records: &ViewRecords) -> Action {
        if matches!(self.focus, Focus::ConfirmOverwrite(_)) {
            match (key.code, key.kind, key.modifiers) {
                (KeyCode::Esc, KeyEventKind::Press, _) => {
                    self.focus = Focus::Path;
                    self.error = None;
                }
                (KeyCode::Char('y' | 'н' | 'д'), KeyEventKind::Press, KeyModifiers::NONE)
                | (
                    KeyCode::Char('Y' | 'Н' | 'Д'),
                    KeyEventKind::Press,
                    KeyModifiers::NONE | KeyModifiers::SHIFT,
                ) => {
                    return self.save(records);
                }
                _ => {}
            }
            return Action::Continue;
        }

        match (key.code, key.kind) {
            (KeyCode::Esc, KeyEventKind::Press) => return Action::Cancel,
            (KeyCode::Enter, KeyEventKind::Press) => return self.submit(records),
            (KeyCode::Tab | KeyCode::BackTab, KeyEventKind::Press) => {
                let reverse = key.code == KeyCode::BackTab;
                self.focus = match (&self.focus, reverse, self.rows.is_empty()) {
                    (Focus::Format, true, true) | (Focus::Path, false, true) => Focus::Count,
                    (Focus::Format, ..) | (Focus::Count, true, _) => Focus::Path,
                    _ => Focus::Format,
                };
            }
            _ if matches!(self.focus, Focus::Format) => {
                let step = match key.code {
                    KeyCode::Left | KeyCode::Up => FORMATS.len() - 1,
                    KeyCode::Right | KeyCode::Down => 1,
                    _ => return Action::Continue,
                };
                let previous_format = self.selected_format;
                self.selected_format = (previous_format + step) % FORMATS.len();
                self.error = None;
                if !self.custom_path {
                    let extension = LABELS[self.selected_format].to_ascii_lowercase();
                    let end = self.path.len();
                    self.path
                        .replace_range(end - LABELS[previous_format].len().., &extension);
                    self.cursor = self.path.len();
                }
            }
            _ if matches!(self.focus, Focus::Count) => self.edit_count(key),
            _ => self.edit_path(key),
        }
        Action::Continue
    }

    fn edit_count(&mut self, key: KeyEvent) {
        match (key.code, key.modifiers) {
            (KeyCode::Char(digit), KeyModifiers::NONE | KeyModifiers::SHIFT)
                if digit.is_ascii_digit() =>
            {
                self.count.push(digit);
            }
            (KeyCode::Backspace, _) => {
                self.count.pop();
            }
            (KeyCode::Char('u' | 'г'), KeyModifiers::CONTROL) => self.count.clear(),
            _ => return,
        }
        self.fresh = None;
        self.error = None;
    }

    fn submit(&mut self, records: &ViewRecords) -> Action {
        if self.rows.is_empty() && self.fresh.is_none() {
            match self.count.parse::<i64>() {
                Ok(count) if usize::try_from(count) == Ok(self.loaded_count) => {}
                Ok(count) if count > 0 => return Action::Load(count),
                _ => {
                    self.focus = Focus::Count;
                    self.error = Some("Укажите положительное количество записей".into());
                    return Action::Continue;
                }
            }
        }
        self.save(records)
    }

    pub(super) fn finish_load(
        &mut self,
        records: &ViewRecords,
        result: Result<ViewRecords, String>,
    ) -> Action {
        match result {
            Ok(fresh) => {
                self.fresh = Some(fresh);
                self.save(records)
            }
            Err(error) => {
                self.error = Some(error);
                Action::Continue
            }
        }
    }

    fn edit_path(&mut self, key: KeyEvent) {
        let prev = self.path[..self.cursor]
            .char_indices()
            .next_back()
            .map(|(offset, _)| offset);
        let next = self.path[self.cursor..]
            .chars()
            .next()
            .map(|ch| self.cursor + ch.len_utf8());
        match (key.code, key.modifiers) {
            (KeyCode::Home, _) => self.cursor = 0,
            (KeyCode::End, _) => self.cursor = self.path.len(),
            (KeyCode::Left, _) => self.cursor = prev.unwrap_or(self.cursor),
            (KeyCode::Right, _) => self.cursor = next.unwrap_or(self.cursor),
            (KeyCode::Backspace, _) if let Some(prev) = prev => {
                self.path.drain(prev..self.cursor);
                self.cursor = prev;
            }
            (KeyCode::Delete, _) if let Some(next) = next => {
                self.path.drain(self.cursor..next);
            }
            (KeyCode::Char('u' | 'г'), KeyModifiers::CONTROL) => {
                self.path.clear();
                self.cursor = 0;
            }
            (KeyCode::Char(ch), KeyModifiers::NONE | KeyModifiers::SHIFT) if !ch.is_control() => {
                self.path.insert(self.cursor, ch);
                self.cursor += ch.len_utf8();
            }
            _ => return,
        }
        if !matches!(
            key.code,
            KeyCode::Home | KeyCode::End | KeyCode::Left | KeyCode::Right
        ) {
            self.custom_path = true;
            self.error = None;
        }
    }

    fn save(&mut self, records: &ViewRecords) -> Action {
        let path = Path::new(&self.path);
        let previous = match &self.focus {
            Focus::ConfirmOverwrite(previous) => Some(previous),
            _ => None,
        };
        let result = (|| {
            let dir = path.parent().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "Укажите путь к файлу")
            })?;
            if previous.is_none()
                && let Ok(current) = fs::symlink_metadata(path)
                && current.is_file()
            {
                return Ok(Some(current));
            }
            let dir = if dir.as_os_str().is_empty() {
                Path::new(".")
            } else {
                dir
            };
            let mut file = NamedTempFile::new_in(dir)?;
            FORMATS[self.selected_format].write_selected(
                self.fresh.as_ref().unwrap_or(records),
                &self.rows,
                &self.columns,
                file.as_file_mut(),
            )?;
            if let Some(previous) = previous {
                match fs::symlink_metadata(path) {
                    Ok(current) if current.is_file() => {
                        if !same_destination(previous, &current) {
                            return Ok(Some(current));
                        }
                        // The check and rename are separate filesystem operations.
                        file.persist(path)?;
                        return Ok(None);
                    }
                    Ok(_) => {}
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                }
            }
            match file.persist_noclobber(path) {
                Ok(_) => Ok(None),
                Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
                    match fs::symlink_metadata(path) {
                        Ok(current) if current.is_file() => Ok(Some(current)),
                        _ => Err(error.into()),
                    }
                }
                Err(error) => Err(error.into()),
            }
        })();
        match result {
            Ok(None) => Action::Saved(path.to_owned()),
            Ok(Some(current)) => {
                self.error = previous.map(|_| "Файл изменился".to_owned());
                self.focus = Focus::ConfirmOverwrite(current);
                Action::Continue
            }
            Err(error) => {
                self.focus = Focus::Path;
                self.error = Some(format!(
                    "Не удалось сохранить: {}",
                    single_line(&error.to_string())
                ));
                Action::Continue
            }
        }
    }

    pub(super) fn render(&self, frame: &mut Frame<'_>, area: Rect) {
        let width = area.width.min(72);
        let height = area.height.min(9);
        let popup = Rect::new(
            area.x + (area.width - width) / 2,
            area.y + (area.height - height) / 2,
            width,
            height,
        );
        let block = Block::bordered().title(" Экспорт записей ");
        let content = block.inner(popup);
        frame.render_widget(Clear, popup);
        frame.render_widget(block, popup);
        if content.is_empty() {
            return;
        }
        if matches!(self.focus, Focus::ConfirmOverwrite(_)) {
            let reason = self.error.as_deref().unwrap_or("Файл уже существует");
            let message = format!("{reason}\ny — перезаписать · Esc — назад\n{}", self.path);
            frame.render_widget(Paragraph::new(message).wrap(Wrap { trim: true }), content);
            return;
        }
        let [count_line, format, label, path, message] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Fill(1),
        ])
        .areas(content);
        let count_focused = matches!(self.focus, Focus::Count);
        let summary = if let Some(error) = self.error.as_deref().filter(|_| message.is_empty()) {
            Line::raw(error)
        } else if self.rows.is_empty() {
            Line::from(vec![
                Span::raw("Количество записей: "),
                Span::styled(
                    self.count.as_str(),
                    if count_focused {
                        SELECTION_STYLE
                    } else {
                        Style::default()
                    },
                ),
                Span::raw(format!(" (загружено: {})", self.loaded_count)),
            ])
        } else {
            Line::raw(format!("Выделено строк: {}", self.rows.len()))
        };
        if count_focused && !count_line.is_empty() && (self.error.is_none() || !message.is_empty())
        {
            let cursor = Span::raw("Количество записей: ").width() + self.count.len();
            frame.set_cursor_position((
                count_line.x + cursor.min(usize::from(count_line.width - 1)) as u16,
                count_line.y,
            ));
        }
        frame.render_widget(Paragraph::new(summary), count_line);
        let mut choices = vec![Span::raw("Формат: ")];
        for (index, name) in LABELS.iter().enumerate() {
            let style = if index != self.selected_format {
                Style::default()
            } else if matches!(self.focus, Focus::Format) {
                SELECTION_STYLE
            } else {
                Style::new().add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
            };
            choices.push(Span::styled(format!(" {name} "), style));
        }
        frame.render_widget(Paragraph::new(Line::from(choices)), format);
        let path_style = if matches!(self.focus, Focus::Path) {
            SELECTION_STYLE
        } else {
            Style::default()
        };
        frame.render_widget(
            Paragraph::new(Span::styled("Путь сохранения:", path_style)),
            label,
        );
        if !path.is_empty() {
            let cursor_column = Span::raw(&self.path[..self.cursor]).width();
            let scroll = cursor_column.saturating_sub(usize::from(path.width - 1));
            frame.render_widget(
                Paragraph::new(self.path.as_str())
                    .scroll((0, u16::try_from(scroll).unwrap_or(u16::MAX))),
                path,
            );
            if matches!(self.focus, Focus::Path) {
                let visible_column = cursor_column - scroll;
                frame.set_cursor_position((path.x + visible_column as u16, path.y));
            }
        }
        let hint =
            "Tab — поле · ←/→ — формат · Enter — сохранить · Esc — отмена\nCtrl+U — очистить поле";
        frame.render_widget(
            Paragraph::new(self.error.as_deref().unwrap_or(hint)).wrap(Wrap { trim: true }),
            message,
        );
    }
}

fn same_destination(previous: &fs::Metadata, current: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        if (
            previous.dev(),
            previous.ino(),
            previous.ctime(),
            previous.ctime_nsec(),
        ) != (
            current.dev(),
            current.ino(),
            current.ctime(),
            current.ctime_nsec(),
        ) {
            return false;
        }
    }
    previous.len() == current.len()
        && previous.modified().ok() == current.modified().ok()
        && previous.created().ok() == current.created().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    fn empty_records() -> ViewRecords {
        ViewRecords {
            columns: Vec::new(),
            headers: vec!["Имя".into()],
            rows: vec![],
        }
    }

    #[test]
    fn switching_formats_updates_the_default_extension() {
        let records = empty_records();
        let mut dialog = Dialog::new("Детали/архив", 0, HashSet::new(), Vec::new());
        let date = dialog
            .path
            .strip_prefix("./Детали_архив_")
            .and_then(|name| name.strip_suffix(".tsv"))
            .expect("default path includes a compact date and TSV extension");
        assert_eq!(date.len(), 8);
        assert!(date.bytes().all(|byte| byte.is_ascii_digit()));
        for expected in [
            format!("./Детали_архив_{date}.csv"),
            format!("./Детали_архив_{date}.xlsx"),
            format!("./Детали_архив_{date}.tsv"),
        ] {
            dialog.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE), &records);
            assert_eq!(dialog.path, expected);
        }
    }

    #[test]
    fn changed_destination_requires_a_new_confirmation() {
        let records = empty_records();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("records.tsv");
        fs::write(&path, "old data").unwrap();
        let mut dialog = Dialog::new("Детали", 0, HashSet::new(), Vec::new());
        dialog.path = path.to_str().unwrap().to_owned();
        assert!(matches!(dialog.save(&records), Action::Continue));

        fs::write(&path, "data from another export").unwrap();
        let confirm = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE);
        assert!(matches!(
            dialog.handle_key(confirm, &records),
            Action::Continue
        ));
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "data from another export"
        );
        assert!(matches!(
            dialog.handle_key(confirm, &records),
            Action::Saved(_)
        ));
    }

    #[test]
    fn existing_path_is_confirmed_before_encoding_the_workbook() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("records.xlsx");
        fs::write(&path, "old data").unwrap();
        let mut dialog = Dialog::new("Детали", 0, HashSet::new(), Vec::new());
        dialog.path = path.to_str().unwrap().to_owned();
        dialog.selected_format = 2;
        let mut records = empty_records();
        records.headers[0] = "x".repeat(32_768);

        assert!(matches!(dialog.save(&records), Action::Continue));
        assert!(matches!(dialog.focus, Focus::ConfirmOverwrite(_)));
        assert_eq!(fs::read_to_string(path).unwrap(), "old data");
    }

    #[test]
    fn confirmation_is_visible_in_a_short_terminal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("records.tsv");
        fs::write(&path, "old data").unwrap();
        let mut dialog = Dialog::new("Детали", 0, HashSet::new(), Vec::new());
        dialog.path = path.to_str().unwrap().to_owned();
        assert!(matches!(dialog.save(&empty_records()), Action::Continue));

        let mut terminal = Terminal::new(TestBackend::new(72, 6)).unwrap();
        terminal
            .draw(|frame| dialog.render(frame, frame.area()))
            .unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(text.contains("y — перезаписать"), "{text}");
    }
}
