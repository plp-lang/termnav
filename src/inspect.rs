use std::io::{self, Write};

use as2mca_api::responses::{Class, Column, View};
use serde::Serialize;
use serde_json::Value;

use crate::export::Format;

pub(crate) trait Fields: Serialize {
    const HEADERS: &'static [&'static str];

    fn cells(&self) -> io::Result<impl Iterator<Item = String>> {
        let value = serde_json::to_value(self).map_err(io::Error::other)?;
        let mut attributes = match value {
            Value::Object(attributes) => attributes,
            _ => return Err(io::Error::other("Ожидались поля структуры")),
        };
        Ok(Self::HEADERS
            .iter()
            .map(move |field| match attributes.remove(&format!("@{field}")) {
                None | Some(Value::Null) => String::new(),
                Some(Value::String(value)) => value,
                Some(value) => value.to_string(),
            }))
    }
}

impl Fields for Class {
    const HEADERS: &'static [&'static str] = &[
        "ID",
        "Name",
        "BaseClassID",
        "EntityID",
        "IsKernelType",
        "ClassInterface",
        "Flags",
        "MenuCaption",
        "IsAccessible",
        "PadLength",
        "DataSize",
        "DataPrecision",
        "Properties",
        "GroupID",
    ];
}

impl Fields for View {
    const HEADERS: &'static [&'static str] = &[
        "ID",
        "Name",
        "ShortName",
        "IsDefault",
        "Properties",
        "Distance",
        "ObjectRights",
        "ToPrinter",
        "ToFile",
        "OrderBy",
        "Hints",
        "CellStyleScript",
        "SourceID",
        "ExtensionID",
        "FilterMethodShortName",
        "FilterMethodProperties",
    ];
}

impl Fields for Column {
    const HEADERS: &'static [&'static str] = &[
        "Name",
        "Width",
        "Align",
        "Position",
        "Qual",
        "Alias",
        "Base",
        "IsSizeable",
        "IsInvisible",
        "AbilityPerformOperation",
        "IsCellStyle",
        "IsEditable",
        "ReferenceID",
        "TargetClassID",
        "ReferenceType",
        "Logging",
    ];
}

pub(crate) fn write<'a, T: Fields + 'a>(
    format: Format,
    rows: impl IntoIterator<Item = &'a T>,
    output: impl Write,
) -> io::Result<()> {
    let rows: Vec<Vec<String>> = rows
        .into_iter()
        .map(|row| row.cells().map(Iterator::collect))
        .collect::<io::Result<_>>()?;
    let headers = T::HEADERS.iter().copied().map(str::to_owned).collect();
    let lines = std::iter::once(&headers)
        .chain(&rows)
        .map(|row| row.iter().map(String::as_str));
    format.write_lines(lines, output)
}
