use std::{
    borrow::Cow,
    io::{self, Write},
    path::{Path, PathBuf},
};

use as2mca_api::{
    client::Client,
    responses::{Column, ColumnBase},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph, Wrap},
};
use tempfile::NamedTempFile;

use super::{SELECTION_STYLE, back_key, help, save_path};
use crate::{
    names::single_line,
    view_records::{SYSTEM_COLUMNS, ViewRecord},
};

#[derive(Clone, Copy)]
pub(super) enum Kind {
    Clob,
    Blob,
}

impl Kind {
    pub(super) fn of_column(column: &Column) -> Option<Self> {
        match (column.base, column.target_class_id.as_deref()) {
            (ColumnBase::Ole, Some("CLOB")) => Some(Self::Clob),
            (ColumnBase::Ole, Some("BLOB")) => Some(Self::Blob),
            _ => None,
        }
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Clob => "CLOB",
            Self::Blob => "BLOB",
        }
    }
}

enum Screen {
    Choice,
    Path,
    Preview(help::Popup<'static>),
}

pub(super) enum Action {
    Continue,
    Close,
    Load,
    Saved(PathBuf),
}

pub(super) struct Dialog {
    pub(super) kind: Kind,
    title: String,
    object_id: String,
    class_id: String,
    qual: String,
    download: bool,
    screen: Screen,
    path: String,
    cursor: usize,
    bytes: Option<Vec<u8>>,
    error: Option<String>,
}

impl Dialog {
    pub(super) fn new(kind: Kind, column: &Column, row: &ViewRecord) -> Result<Self, &'static str> {
        let [id, class] = SYSTEM_COLUMNS;
        let field = |name| {
            row.items
                .iter()
                .rfind(|item| item.column_name == name)
                .map(|item| item.value.trim())
                .filter(|value| !value.is_empty())
        };
        let object_id = field(id).ok_or("В записи отсутствует ID объекта")?;
        let class_id = field(class).ok_or("В записи отсутствует CLASS_ID объекта")?;
        let qual = column.qual.trim();
        if qual.is_empty() {
            return Err("В колонке отсутствует Qual");
        }
        let stem = qual.replace(
            |ch: char| ch.is_control() || r#"<>:"/\|?*"#.contains(ch),
            "_",
        );
        let stem = stem.trim_end_matches([' ', '.']);
        let stem = if stem.is_empty() { "data" } else { stem };
        let path = format!("{stem}.{}", kind.name().to_ascii_lowercase());
        Ok(Self {
            kind,
            title: column.name.clone(),
            object_id: object_id.to_owned(),
            class_id: class_id.to_owned(),
            qual: qual.to_owned(),
            download: false,
            screen: Screen::Choice,
            cursor: path.len(),
            path,
            bytes: None,
            error: None,
        })
    }

    pub(super) fn is_editing_input(&self) -> bool {
        matches!(self.screen, Screen::Path)
    }

    pub(super) async fn load(&self, client: &Client, session: &str) -> Result<Vec<u8>, String> {
        let [object, class, qual] = [&*self.object_id, &*self.class_id, &*self.qual];
        let api_error = |error| format!("Не удалось загрузить {}: {error}", self.kind.name());
        match self.kind {
            Kind::Clob => client
                .clob_load(session, object, class, qual)
                .await
                .map(String::into_bytes)
                .map_err(api_error),
            Kind::Blob => {
                let encoded = client
                    .blob_load(session, object, class, qual)
                    .await
                    .map_err(api_error)?;
                let encoded: Cow<'_, [u8]> = if encoded.bytes().any(|b| b.is_ascii_whitespace()) {
                    Cow::Owned(
                        encoded
                            .bytes()
                            .filter(|b| !b.is_ascii_whitespace())
                            .collect(),
                    )
                } else {
                    Cow::Borrowed(encoded.as_bytes())
                };
                STANDARD
                    .decode(encoded)
                    .map_err(|error| format!("Некорректный Base64 в BLOB: {error}"))
            }
        }
    }

    pub(super) fn finish_load(&mut self, result: Result<Vec<u8>, String>) -> Action {
        match result {
            Ok(bytes) => {
                self.bytes = Some(bytes);
                self.submit()
            }
            Err(error) => {
                self.error = Some(error);
                Action::Continue
            }
        }
    }

    pub(super) fn handle_key(&mut self, key: KeyEvent) -> Action {
        match &mut self.screen {
            Screen::Preview(popup) => {
                if popup.handle_key(key) {
                    return Action::Close;
                }
            }
            Screen::Choice => {
                if back_key(key) {
                    return Action::Close;
                }
                match (key.code, key.kind, key.modifiers) {
                    (KeyCode::Enter, KeyEventKind::Press, KeyModifiers::NONE) if self.download => {
                        self.screen = Screen::Path;
                        self.error = None;
                    }
                    (KeyCode::Enter, KeyEventKind::Press, KeyModifiers::NONE) => {
                        return self.submit();
                    }
                    (KeyCode::Left | KeyCode::Up, _, KeyModifiers::NONE) => self.download = false,
                    (KeyCode::Right | KeyCode::Down, _, KeyModifiers::NONE) => self.download = true,
                    (KeyCode::Tab, KeyEventKind::Press, KeyModifiers::NONE) => {
                        self.download = !self.download;
                    }
                    _ => {}
                }
            }
            Screen::Path => match (key.code, key.kind, key.modifiers) {
                (KeyCode::Esc, KeyEventKind::Press, _) => {
                    self.screen = Screen::Choice;
                    self.error = None;
                }
                (KeyCode::Enter, KeyEventKind::Press, KeyModifiers::NONE) => return self.submit(),
                _ => {
                    if save_path::edit(&mut self.path, &mut self.cursor, key) {
                        self.error = None;
                    }
                }
            },
        }
        Action::Continue
    }

    fn submit(&mut self) -> Action {
        if matches!(self.screen, Screen::Choice) {
            let Some(bytes) = self.bytes.take() else {
                return Action::Load;
            };
            let text = String::from_utf8(bytes)
                .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned());
            self.screen = Screen::Preview(help::Popup::value(self.title.clone(), text));
            return Action::Continue;
        }
        let path = Path::new(&self.path);
        if path.file_name().is_none() || self.path.trim().is_empty() {
            self.error = Some("Укажите путь к файлу".into());
            return Action::Continue;
        }
        let Some(bytes) = &self.bytes else {
            return Action::Load;
        };
        match save(path, bytes) {
            Ok(()) => Action::Saved(path.to_owned()),
            Err(error) => {
                self.error = Some(if error.kind() == io::ErrorKind::AlreadyExists {
                    "Файл уже существует · укажите другой путь".into()
                } else {
                    format!("Не удалось сохранить: {error}")
                });
                Action::Continue
            }
        }
    }

    pub(super) fn render(&mut self, frame: &mut Frame<'_>, area: Rect) {
        if let Screen::Preview(popup) = &mut self.screen {
            popup.render(frame, area);
            return;
        }
        let (width, height) = (area.width.min(72), area.height.min(7));
        let popup = Rect::new(
            area.x + (area.width - width) / 2,
            area.y + (area.height - height) / 2,
            width,
            height,
        );
        let title = format!(" {} · {} ", self.kind.name(), single_line(&self.title));
        let block = Block::bordered().title(title);
        let content = block.inner(popup);
        frame.render_widget(Clear, popup);
        frame.render_widget(block, popup);
        let [label, path, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(u16::from(self.is_editing_input())),
            Constraint::Fill(1),
        ])
        .areas(content);
        let hint = if self.is_editing_input() {
            frame.render_widget(Paragraph::new("Путь сохранения:"), label);
            save_path::render(frame, path, &self.path, self.cursor, true);
            "Enter — скачать · Esc — назад · Ctrl+U — очистить путь"
        } else {
            let choices = [(" Посмотреть ", false), (" Скачать ", true)].map(|(text, download)| {
                Span::styled(
                    text,
                    if download == self.download {
                        SELECTION_STYLE
                    } else {
                        Style::default()
                    },
                )
            });
            frame.render_widget(Paragraph::new(Line::from_iter(choices).centered()), label);
            "←/→ — действие · Enter — выбрать · Esc — закрыть"
        };
        let message = self
            .error
            .as_deref()
            .map(single_line)
            .unwrap_or(Cow::Borrowed(hint));
        frame.render_widget(Paragraph::new(message).wrap(Wrap { trim: true }), footer);
    }
}

fn save(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut file = NamedTempFile::new_in(dir)?;
    file.write_all(bytes)?;
    file.persist_noclobber(path)?;
    Ok(())
}
