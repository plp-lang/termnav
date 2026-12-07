use std::{
    borrow::Cow,
    io::{self, Write},
};

use as2mca_api::responses::{Class, View};

pub(crate) const HEADERS: [&str; 2] = ["Короткое имя", "Полное имя"];

pub(crate) trait Named {
    fn names(&self) -> [&str; 2];
}

impl Named for Class {
    fn names(&self) -> [&str; 2] {
        [&self.id, &self.name]
    }
}

impl Named for View {
    fn names(&self) -> [&str; 2] {
        [&self.short_name, &self.name]
    }
}

pub(crate) fn cells(row: &impl Named) -> [Cow<'_, str>; 2] {
    row.names().map(single_line)
}

pub(crate) fn single_line(value: &str) -> Cow<'_, str> {
    if value.contains(char::is_control) {
        Cow::Owned(value.replace(char::is_control, " "))
    } else {
        Cow::Borrowed(value)
    }
}

pub(crate) fn matching<'a, T: Named + 'a>(
    rows: impl Iterator<Item = &'a T>,
    query: &str,
) -> impl Iterator<Item = &'a T> {
    let query = query.to_lowercase();
    rows.filter(move |row| {
        query.is_empty()
            || cells(*row)
                .iter()
                .any(|value| value.to_lowercase().contains(&query))
    })
}

pub(crate) fn write_list<'a, T: Named + 'a>(
    mut output: impl Write,
    rows: impl IntoIterator<Item = &'a T>,
) -> io::Result<()> {
    writeln!(output, "{}", HEADERS.join("\t"))?;
    for row in rows {
        writeln!(output, "{}", cells(row).join("\t"))?;
    }
    output.flush()
}
