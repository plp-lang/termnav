//! Export formats for tables.

use std::{
    collections::HashSet,
    io::{self, Write},
};

use clap::ValueEnum;
use rust_xlsxwriter::{Format as CellFormat, Workbook};

use crate::{names::single_line, view_records::ViewRecords};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum Format {
    #[default]
    Tsv,
    Csv,
    Xlsx,
}

impl Format {
    pub(crate) fn write(self, records: &ViewRecords, output: impl Write) -> io::Result<()> {
        self.write_selected(records, &HashSet::new(), &[], output)
    }

    /// Empty selections include all rows or columns. Column indices are in export order.
    pub(crate) fn write_selected(
        self,
        records: &ViewRecords,
        rows: &HashSet<usize>,
        columns: &[usize],
        mut output: impl Write,
    ) -> io::Result<()> {
        let all_columns;
        let columns = if columns.is_empty() {
            all_columns = (0..records.headers.len()).collect::<Vec<_>>();
            &all_columns
        } else {
            columns
        };
        if self == Self::Tsv && columns.is_empty() {
            return output.flush();
        }
        let headers = (!columns.is_empty()).then_some(records.headers.as_slice());
        let selected_rows = records
            .rows
            .iter()
            .enumerate()
            .filter(|(index, _)| rows.is_empty() || rows.contains(index))
            .map(|(_, row)| row.cells.as_slice());
        let lines = headers
            .into_iter()
            .chain(selected_rows)
            .map(|cells| columns.iter().map(move |&index| cells[index].as_str()));
        self.write_lines(lines, output)
    }

    pub(crate) fn write_lines<'a>(
        self,
        lines: impl IntoIterator<Item = impl IntoIterator<Item = &'a str>>,
        mut output: impl Write,
    ) -> io::Result<()> {
        match self {
            Self::Tsv => {
                for line in lines {
                    for (index, cell) in line.into_iter().enumerate() {
                        if index > 0 {
                            output.write_all(b"\t")?;
                        }
                        output.write_all(single_line(cell).as_bytes())?;
                    }
                    output.write_all(b"\n")?;
                }
            }
            Self::Csv => {
                let mut csv = csv::Writer::from_writer(&mut output);
                for line in lines {
                    csv.write_record(line)?;
                }
                csv.flush()?;
            }
            Self::Xlsx => {
                let mut workbook = Workbook::new();
                let sheet = workbook.add_worksheet();
                // A format keeps empty cells in the worksheet's used range.
                let cell_format = CellFormat::new();
                for (row, line) in lines.into_iter().enumerate() {
                    let row = u32::try_from(row).map_err(io::Error::other)?;
                    for (column, value) in line.into_iter().enumerate() {
                        let column = u16::try_from(column).map_err(io::Error::other)?;
                        sheet
                            .write_string_with_format(row, column, value, &cell_format)
                            .map_err(io::Error::other)?;
                    }
                }
                output.write_all(&workbook.save_to_buffer().map_err(io::Error::other)?)?;
            }
        }
        output.flush()
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Read};

    use super::*;
    use crate::view_records::ViewRecord;

    #[test]
    fn xlsx_keeps_trailing_empty_rows_and_columns() {
        let records = ViewRecords {
            headers: vec!["Name".into(), String::new()],
            rows: vec![ViewRecord {
                cells: vec![String::new(), String::new()],
                items: vec![],
            }],
            columns: vec![],
        };
        let mut output = Vec::new();
        Format::Xlsx.write(&records, &mut output).unwrap();
        let mut archive = zip::ZipArchive::new(Cursor::new(output)).unwrap();
        let mut xml = String::new();
        archive
            .by_name("xl/worksheets/sheet1.xml")
            .unwrap()
            .read_to_string(&mut xml)
            .unwrap();
        assert!(xml.contains(r#"<dimension ref="A1:B2"/>"#), "{xml}");
    }

    #[test]
    fn csv_keeps_empty_records_when_no_columns_are_visible() {
        let records = ViewRecords {
            headers: vec![],
            rows: vec![ViewRecord {
                cells: vec![],
                items: vec![],
            }],
            columns: vec![],
        };
        let mut output = Vec::new();
        Format::Csv.write(&records, &mut output).unwrap();
        assert_eq!(output, b"\"\"\n");
    }
}
