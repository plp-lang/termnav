use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use ratatui::{
    Frame,
    layout::Rect,
    style::Modifier,
    text::{Line, Span},
    widgets::Clear,
};

use super::{back_key, opens, popup_block, wrap_shortcuts};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::terminal) enum Section {
    Common,
    Classes,
    Views,
    Search,
    Records,
    ColumnSums,
    ColumnStatistics,
    BackwardReferences,
    Selection,
    RecordInfo,
    History,
    Filter,
    Menu,
    Edit,
    Commands,
    Export,
    Overwrite,
    File,
    Path,
    Value,
    Count,
    Pipe,
    PipeName,
    Loading,
    Cancel,
    Cancelling,
    Exit,
    Help,
}

struct Topic(
    Section,
    &'static str,
    &'static [(&'static str, &'static str)],
);

const TOPICS: &[Topic] = &[
    Topic(
        Section::Common,
        "Общие команды",
        &[
            ("h", "Открыть справку вне ввода текста"),
            ("p", "Открыть палитру команд вне ввода текста"),
            ("d", "Открыть отладочный канал вне ввода текста"),
            ("r", "Обновить список или таблицу записей"),
            ("Ctrl+c, Ctrl+d", "Запросить выход из приложения"),
        ],
    ),
    Topic(
        Section::Classes,
        "Справочники",
        &[
            ("↑ ↓", "Выбрать справочник"),
            ("Enter", "Открыть список представлений"),
            ("f", "Задать фильтр для представления по умолчанию"),
            ("i", "Показать или скрыть свойства справочников"),
            (
                "y, Y, н, Н",
                "Скопировать короткое имя справочника или ячейку в режиме свойств",
            ),
            ("1–9", "Выбрать пункт меню групп по номеру"),
            ("1", "Показать все справочники на первой странице меню"),
            (
                "2",
                "Показать справочники без группы на первой странице меню",
            ),
            ("Esc", "Сбросить поиск"),
            ("q", "Запросить выход из приложения"),
        ],
    ),
    Topic(
        Section::Views,
        "Представления",
        &[
            ("↑ ↓", "Выбрать представление"),
            ("Enter", "Открыть записи"),
            ("f", "Задать фильтр и открыть записи"),
            ("i", "Показать или скрыть свойства представлений"),
            ("← →", "Перейти к соседней колонке свойств"),
            (
                "y, Y, н, Н",
                "Скопировать короткое имя представления или ячейку в режиме свойств",
            ),
            ("Esc, q", "Вернуться к справочникам"),
        ],
    ),
    Topic(
        Section::Search,
        "Поиск в списках и записях",
        &[
            (
                "/, .",
                "Начать поиск в списке или по видимым полям загруженных записей",
            ),
            ("Backspace", "Удалить последний символ запроса"),
            (
                "Enter",
                "Открыть выбранный пункт списка или перейти к таблице записей",
            ),
            ("Esc", "Сбросить поиск и выйти из поля ввода"),
        ],
    ),
    Topic(
        Section::Records,
        "Записи",
        &[
            ("↑ ↓", "Выбрать запись"),
            ("← →", "Выбрать колонку"),
            (
                "Enter",
                "Открыть ссылку, коллекцию, файл или значение ячейки",
            ),
            ("i", "Открыть инспектор колонок"),
            ("y, Y, н, Н", "Скопировать значение ячейки"),
            (
                "b",
                "Показать объекты, которые ссылаются на выбранную запись",
            ),
            ("f", "Открыть фильтр по колонкам"),
            ("e", "Экспортировать записи"),
            ("n", "Подсчитать записи"),
            ("g, G, п, П", "Подсчёт суммы по колонкам"),
            ("t, T, е, Е", "Статистика по колонке"),
            ("s", "Показать историю состояний записи"),
            ("v", "Показать историю значения ячейки"),
            ("Esc", "Сбросить активный поиск"),
            (
                "Esc, q",
                "Снять отметки или вернуться назад, если отметок нет",
            ),
        ],
    ),
    Topic(
        Section::ColumnSums,
        "Подсчёт суммы по колонкам",
        &[
            ("Стрелки", "Выбрать строку или колонку"),
            ("Enter", "Открыть значение ячейки"),
            ("y, Y, н, Н", "Скопировать значение ячейки"),
            ("/, .", "Начать поиск по результатам"),
            ("Esc", "Сбросить поиск или вернуться к записям"),
            ("q", "Вернуться к записям"),
        ],
    ),
    Topic(
        Section::BackwardReferences,
        "Обратные ссылки",
        &[
            ("Стрелки", "Выбрать строку или колонку"),
            ("y, Y, н, Н", "Скопировать значение ячейки"),
            ("Enter", "Выбрать представление ссылающегося класса"),
            ("f", "Открыть фильтр по колонкам представления"),
            ("/, .", "Начать поиск по обратным ссылкам"),
            ("Esc", "Сбросить поиск или вернуться к исходной записи"),
            ("q", "Вернуться к исходной записи"),
        ],
    ),
    Topic(
        Section::Selection,
        "Отметки строк и колонок",
        &[
            ("Tab", "Переключиться между строками и заголовками колонок"),
            ("Space", "Начать или закончить выделение диапазона"),
            (
                "Стрелки",
                "Расширить диапазон. Если первая позиция отмечена, снять отметки",
            ),
            (
                "Space дважды",
                "Поставить или снять одну отметку без перемещения",
            ),
        ],
    ),
    Topic(
        Section::RecordInfo,
        "Инспектор колонок",
        &[
            ("Стрелки", "Выбрать строку или колонку"),
            ("y, Y, н, Н", "Скопировать значение ячейки"),
            ("i, Esc, q", "Закрыть инспектор"),
        ],
    ),
    Topic(
        Section::ColumnStatistics,
        "Статистика по колонке",
        &[
            (
                "t, T, е, Е",
                "На экране записей: статистика текущей числовой колонки",
            ),
            (
                "Space",
                "На экране записей: отметить строки для локального расчёта",
            ),
            ("← →", "Выбрать показатель"),
            ("Enter", "Открыть значение ячейки"),
            ("y, Y, н, Н", "Скопировать значение ячейки"),
            ("/, .", "Начать поиск по результатам"),
            ("Esc", "Сбросить поиск или вернуться к записям"),
            ("q", "Вернуться к записям"),
        ],
    ),
    Topic(
        Section::History,
        "История",
        &[
            ("Стрелки", "Выбрать строку или колонку"),
            ("Enter", "Открыть значение ячейки"),
            ("y, Y, н, Н", "Скопировать значение ячейки"),
            ("/, .", "Начать поиск по истории"),
            ("Esc", "Сбросить поиск или закрыть историю"),
            ("q", "Закрыть историю"),
        ],
    ),
    Topic(
        Section::Filter,
        "Фильтр",
        &[
            ("Стрелки", "Перейти к соседней ячейке"),
            (
                "y, Y, н, Н",
                "Скопировать значение ячейки в режиме навигации",
            ),
            ("Tab, Shift+Tab", "Переключить таблицу, ExtraFilter и Hint"),
            (
                "Enter",
                "Раскрыть имя колонки, выбрать сравнение или изменить значение",
            ),
            (
                "Enter, Space",
                "Включить или выключить учёт регистра для STRING и MEMO",
            ),
            ("a", "Добавить условие ИЛИ и начать ввод"),
            ("Enter на +", "Добавить условие ИЛИ"),
            ("r", "Удалить последнее условие ИЛИ"),
            ("", "Очистить условия текущей колонки через палитру"),
            ("Delete, F3", "Удалить выбранное значение"),
            ("F3 в ExtraFilter или Hint", "Очистить текстовое поле"),
            ("c", "Сбросить все условия, ExtraFilter и Hint"),
            ("f", "Применить фильтр"),
            ("e", "Показать команды для TUI и CLI"),
            ("Esc, q", "Выйти без применения фильтра"),
        ],
    ),
    Topic(
        Section::Menu,
        "Меню фильтра",
        &[
            ("↑ ↓", "Выбрать пункт"),
            ("Home, End", "Перейти к первому или последнему пункту"),
            ("Enter", "Подтвердить выбор"),
            ("Esc", "Вернуться к фильтру"),
            ("q", "Выйти без применения фильтра"),
        ],
    ),
    Topic(
        Section::Edit,
        "Ввод значения фильтра или пути",
        &[
            ("← →", "Переместить курсор на один символ"),
            ("Home, End", "Перейти в начало или конец строки"),
            ("Backspace", "Удалить символ слева от курсора"),
            ("Delete", "Удалить символ справа от курсора"),
            ("Enter", "Завершить ввод или сохранить файл"),
            ("Esc", "Выйти из поля фильтра или отменить сохранение"),
        ],
    ),
    Topic(
        Section::Commands,
        "Команды представления",
        &[
            ("↑ ↓", "Прокрутить список команд"),
            ("← →", "Прокрутить длинную команду"),
            ("Enter, Esc, q", "Закрыть окно команд"),
        ],
    ),
    Topic(
        Section::Export,
        "Экспорт записей",
        &[
            ("Tab", "Перейти к следующему полю"),
            ("Shift+Tab", "Вернуться к предыдущему полю"),
            ("Стрелки", "Выбрать формат файла"),
            ("0–9", "Ввести количество записей"),
            ("Backspace", "Удалить последнюю цифру"),
            ("Ctrl+u", "Очистить количество записей или путь"),
            ("Enter", "Начать экспорт"),
            ("Esc", "Отменить экспорт"),
        ],
    ),
    Topic(
        Section::Overwrite,
        "Замена файла",
        &[
            ("y", "Заменить существующий файл"),
            ("Esc", "Вернуться к выбору пути"),
        ],
    ),
    Topic(
        Section::File,
        "Файл в ячейке",
        &[
            ("Tab, стрелки", "Выбрать просмотр или сохранение"),
            ("Enter", "Выполнить выбранное действие"),
            ("Esc, q", "Закрыть окно файла"),
        ],
    ),
    Topic(
        Section::Path,
        "Путь для сохранения файла",
        &[
            ("Ctrl+u", "Очистить путь"),
            ("Enter", "Сохранить файл"),
            ("Esc", "Вернуться к выбору действия"),
        ],
    ),
    Topic(
        Section::Value,
        "Просмотр значения",
        &[
            ("↑ ↓", "Прокрутить текст"),
            ("Enter, Esc, q", "Закрыть окно значения"),
        ],
    ),
    Topic(
        Section::Count,
        "Подсчёт записей",
        &[
            ("↑ ↓", "Прокрутить результат"),
            ("n, Enter, Esc, q", "Закрыть результат подсчёта"),
        ],
    ),
    Topic(
        Section::Pipe,
        "Отладочный канал",
        &[
            ("a", "Добавить канал"),
            ("r", "Закрыть вкладку, кроме канала сеанса"),
            ("1–9, 0", "Выбрать вкладку по номеру (0 открывает десятую)"),
            ("", "Очистить журнал текущей вкладки через палитру"),
            ("↑ ↓", "Прокрутить журнал на строку"),
            ("PageUp, PageDown", "Прокрутить журнал на страницу"),
            ("← →", "Прокрутить журнал по горизонтали"),
            ("End", "Перейти к последнему сообщению"),
            ("d, Esc, q", "Закрыть отладочный канал"),
        ],
    ),
    Topic(
        Section::PipeName,
        "Имя канала",
        &[
            ("Backspace", "Удалить последний символ"),
            ("Enter", "Открыть канал"),
            ("Esc", "Отменить ввод имени"),
        ],
    ),
    Topic(
        Section::Loading,
        "Загрузка",
        &[("Esc, q", "Открыть окно отмены запроса")],
    ),
    Topic(
        Section::Cancel,
        "Отмена запроса",
        &[("Enter", "Отменить запрос"), ("Esc", "Продолжить загрузку")],
    ),
    Topic(
        Section::Cancelling,
        "Удаление серверного задания",
        &[
            ("p", "Открыть палитру команд"),
            ("d", "Открыть отладочный канал"),
        ],
    ),
    Topic(
        Section::Exit,
        "Подтверждение выхода",
        &[
            ("q", "Подтвердить выход"),
            ("Esc", "Отменить выход"),
            ("← → ↑ ↓", "Выбрать кнопку"),
            ("Enter", "Нажать выбранную кнопку"),
        ],
    ),
    Topic(
        Section::Help,
        "Справка",
        &[
            (
                "",
                "Если терминал не различает автоповтор, нажимайте h, q, Esc и Space коротко.",
            ),
            ("↑ ↓", "Прокрутить на строку"),
            ("PageUp, PageDown", "Прокрутить на страницу"),
            ("Home, End", "Перейти в начало или конец справки"),
            ("h, Esc, q", "Закрыть справку"),
        ],
    ),
];

const GAP: usize = 2;

fn columns(inner: usize) -> usize {
    ((inner + GAP) / (44 + GAP)).max(1)
}

impl Topic {
    fn lines(&self, width: u16) -> Vec<Line<'static>> {
        let mut lines = wrap_shortcuts([self.1].into_iter(), width);
        for line in &mut lines {
            line.style = Modifier::BOLD.into();
        }
        let indent = self
            .2
            .iter()
            .map(|(key, _)| Span::raw(*key).width())
            .max()
            .unwrap_or(0)
            + GAP;
        for &(key, text) in self.2 {
            if usize::from(width) < indent + 10 {
                lines.extend(wrap_shortcuts([key, text].into_iter(), width));
                continue;
            }
            for (i, mut line) in wrap_shortcuts([text].into_iter(), width - indent as u16)
                .into_iter()
                .enumerate()
            {
                let label = if i == 0 { key } else { "" };
                line.spans.insert(0, Span::raw(format!("{label:indent$}")));
                lines.push(line);
            }
        }
        lines
    }
}

pub(in crate::terminal) struct Guide {
    section: Section,
    width: u16,
    lines: Vec<Line<'static>>,
    scroll: usize,
    page: usize,
}

impl Guide {
    fn new(section: Section) -> Self {
        Self {
            section,
            width: 0,
            lines: Vec::new(),
            scroll: 0,
            page: 0,
        }
    }

    fn layout(&mut self, width: u16) {
        let count = columns(width.into());
        let stride = (usize::from(width) + GAP) / count;
        let initial = self.lines.is_empty();
        self.width = width;
        self.lines.clear();
        for row in TOPICS.chunks(count) {
            if !self.lines.is_empty() {
                self.lines.push(Line::default());
            }
            let start = self.lines.len();
            for (column, topic) in row.iter().enumerate() {
                if initial && topic.0 == self.section {
                    self.scroll = start;
                }
                for (i, line) in topic.lines((stride - GAP) as u16).into_iter().enumerate() {
                    if start + i == self.lines.len() {
                        self.lines.push(Line::default());
                    }
                    let target = &mut self.lines[start + i];
                    target.push_span(" ".repeat(column * stride - target.width()));
                    for span in line.spans {
                        target.push_span(span.patch_style(line.style));
                    }
                }
            }
        }
    }

    fn handle_key(&mut self, key: KeyEvent) -> bool {
        if key.kind == KeyEventKind::Release {
            return false;
        }
        if key.kind == KeyEventKind::Press && (back_key(key) || opens(key)) {
            return true;
        }
        self.scroll = match key.code {
            KeyCode::Up => self.scroll.saturating_sub(1),
            KeyCode::Down => self.scroll.saturating_add(1),
            KeyCode::PageUp => self.scroll.saturating_sub(self.page),
            KeyCode::PageDown => self.scroll.saturating_add(self.page),
            KeyCode::Home => 0,
            KeyCode::End => usize::MAX,
            _ => self.scroll,
        }
        .min(self.lines.len().saturating_sub(self.page));
        false
    }

    pub(in crate::terminal) fn render(&mut self, frame: &mut Frame<'_>, area: Rect) {
        if area.is_empty() {
            return;
        }
        frame.render_widget(Clear, area);
        let mut body = area;
        if area.width >= 3 && area.height >= 3 {
            let block = popup_block().title(" Горячие клавиши ");
            body = block.inner(area);
            frame.render_widget(block, area);
        }
        if self.width != body.width {
            self.layout(body.width);
        }
        self.page = usize::from(body.height);
        self.scroll = self.scroll.min(self.lines.len().saturating_sub(self.page));
        for (line, rect) in self.lines[self.scroll..].iter().zip(body.rows()) {
            frame.render_widget(line, rect);
        }
    }
}

pub(in crate::terminal) fn route(
    guide: &mut Option<Guide>,
    key: KeyEvent,
    section: Option<Section>,
) -> bool {
    if let Some(active) = guide {
        if active.handle_key(key) {
            *guide = None;
        }
        return true;
    }
    if opens(key)
        && let Some(section) = section
    {
        *guide = Some(Guide::new(section));
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyModifiers;

    #[test]
    fn grid_wraps_by_row() {
        assert_eq!(columns(89), 1);
        assert_eq!(columns(90), 2);
        let mut guide = Guide::new(Section::Common);
        guide.layout(90);
        let rows: Vec<_> = guide.lines.iter().map(Line::to_string).collect();
        assert!(rows[0].starts_with("Общие команды"));
        assert!(rows[0].ends_with("Справочники"));
        let next = rows
            .iter()
            .position(|row| row.starts_with("Представления"))
            .unwrap();
        assert!(
            rows[..next]
                .iter()
                .any(|row| row.contains("Запросить выход"))
        );
        assert!(rows[next - 1].is_empty());
        assert!(guide.lines.iter().all(|line| line.width() <= 90));
    }

    #[test]
    fn help_reflows_at_end() {
        let mut guide = Guide::new(Section::Common);
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        guide.page = 5;
        for width in [136, 44, 16] {
            guide.layout(width);
            guide.handle_key(key(KeyCode::End));
            assert_eq!(guide.scroll + 5, guide.lines.len());
            guide.handle_key(key(KeyCode::Home));
            guide.handle_key(key(KeyCode::PageDown));
            guide.handle_key(key(KeyCode::Up));
            assert_eq!(guide.scroll, 4);
            guide.handle_key(key(KeyCode::Down));
            guide.handle_key(key(KeyCode::PageUp));
            assert_eq!(guide.scroll, 0);
        }
    }
}
