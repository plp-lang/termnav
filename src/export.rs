//! Text formats for the ordered columns and rows of a view.

use std::io::{self, Write};

use clap::ValueEnum;
use quick_xml::{
    Writer,
    escape::escape,
    events::{BytesDecl, BytesEnd, BytesStart, BytesText, Event},
};
use serde::Serialize;

use crate::view_records::ViewRecords;

/// Supported machine-readable view export formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum Format {
    Json,
    Xml,
    Csv,
}

impl Format {
    /// Writes a complete export, preserving column order and duplicate names.
    ///
    /// # Errors
    /// Returns an error if the output cannot be written or encoded.
    pub(crate) fn write(self, records: &ViewRecords, mut output: impl Write) -> io::Result<()> {
        match self {
            Self::Json => {
                #[derive(Serialize)]
                struct Table<'a> {
                    columns: &'a [String],
                    rows: Vec<&'a [String]>,
                }

                let table = Table {
                    columns: &records.headers,
                    rows: records
                        .rows
                        .iter()
                        .map(|row| row.cells.as_slice())
                        .collect(),
                };
                serde_json::to_writer(&mut output, &table)?;
                output.write_all(b"\n")?;
            }
            Self::Xml => {
                write_xml(records, &mut output)?;
                output.write_all(b"\n")?;
            }
            Self::Csv => {
                let mut csv = csv::Writer::from_writer(&mut output);
                if !records.headers.is_empty() {
                    csv.write_record(&records.headers)?;
                }
                for row in &records.rows {
                    csv.write_record(&row.cells)?;
                }
                csv.flush()?;
            }
        }
        output.flush()
    }
}

fn write_xml(records: &ViewRecords, output: impl Write) -> io::Result<()> {
    let values = records
        .headers
        .iter()
        .chain(records.rows.iter().flat_map(|row| &row.cells));
    if values.flat_map(|value| value.chars()).any(|ch| {
        !matches!(ch, '\t' | '\n' | '\r' | '\u{20}'..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}' | '\u{10000}'..='\u{10FFFF}')
    }) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Записи содержат символ, недопустимый в XML 1.0",
        ));
    }

    let mut xml = Writer::new(output);
    xml.write_event(Event::Decl(BytesDecl::new("1.0", Some("UTF-8"), None)))?;
    xml.write_event(Event::Start(BytesStart::new("view")))?;
    write_xml_values(&mut xml, "columns", "column", &records.headers)?;
    xml.write_event(Event::Start(BytesStart::new("rows")))?;
    for row in &records.rows {
        write_xml_values(&mut xml, "row", "cell", &row.cells)?;
    }
    xml.write_event(Event::End(BytesEnd::new("rows")))?;
    xml.write_event(Event::End(BytesEnd::new("view")))
}

fn write_xml_values(
    xml: &mut Writer<impl Write>,
    container: &str,
    item: &str,
    values: &[String],
) -> io::Result<()> {
    xml.write_event(Event::Start(BytesStart::new(container)))?;
    for value in values {
        xml.write_event(Event::Start(BytesStart::new(item)))?;
        // Literal carriage returns are normalized to line feeds by XML readers.
        let escaped = escape(value);
        let text = if escaped.contains('\r') {
            BytesText::from_escaped(escaped.replace('\r', "&#13;"))
        } else {
            BytesText::from_escaped(escaped)
        };
        xml.write_event(Event::Text(text))?;
        xml.write_event(Event::End(BytesEnd::new(item)))?;
    }
    xml.write_event(Event::End(BytesEnd::new(container)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view_records::ViewRecord;

    #[test]
    fn invalid_xml_character_does_not_leave_a_partial_document() {
        let records = ViewRecords {
            columns: Vec::new(),
            headers: vec!["Имя".into()],
            rows: vec![ViewRecord {
                cells: vec!["Нулевой символ: \0".into()],
                items: Vec::new(),
            }],
        };
        let mut output = Vec::new();
        let error = Format::Xml.write(&records, &mut output).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(output.is_empty(), "partial XML: {output:?}");
    }
}
