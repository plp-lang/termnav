use std::io::{self, Write};

use as2mca_api::{
    client::Client,
    error::Error as ApiError,
    requests::{CollectionFilter, ObjectFilter, ViewDataCountGetCancelable, ViewDataGetCancelable},
    responses::{Column, ColumnBase, Invisible, Row, RowItem, View},
};
use thiserror::Error;

use crate::names::single_line;

pub(crate) struct ViewRecords {
    pub(crate) headers: Vec<String>,
    pub(crate) rows: Vec<ViewRecord>,
    pub(crate) columns: Vec<Column>,
}

pub(crate) struct ViewRecord {
    pub(crate) cells: Vec<String>,
    pub(crate) items: Vec<RowItem>,
}

impl AsRef<[String]> for ViewRecord {
    fn as_ref(&self) -> &[String] {
        &self.cells
    }
}

#[derive(Clone, Copy)]
pub(crate) enum ReferenceFilter<'a> {
    Object(ObjectFilter),
    Collection(CollectionFilter<'a>),
}

fn reference_filters(
    filter: Option<ReferenceFilter<'_>>,
) -> (Option<ObjectFilter>, Option<CollectionFilter<'_>>) {
    match filter {
        Some(ReferenceFilter::Object(filter)) => (Some(filter), None),
        Some(ReferenceFilter::Collection(filter)) => (None, Some(filter)),
        None => (None, None),
    }
}

#[derive(Debug, Error)]
pub(crate) enum Error {
    #[error("Не удалось загрузить колонки представления: {0}")]
    Columns(#[source] ApiError),
    #[error("Не удалось загрузить записи представления: {0}")]
    Rows(#[source] ApiError),
    #[error("Не удалось подсчитать записи представления: {0}")]
    Count(#[source] ApiError),
}

pub(crate) async fn load(
    client: &Client,
    session_id: &str,
    class_id: &str,
    view: &View,
    rows_limit: i64,
    filter: Option<ReferenceFilter<'_>>,
) -> Result<ViewRecords, Error> {
    let columns = client
        .view_columns_get(session_id, view.id)
        .await
        .map_err(Error::Columns)?;
    let (object_filter, collection_filter) = reference_filters(filter);
    let rows = client
        .view_data_get_cancelable(&ViewDataGetCancelable {
            session_id,
            class_id,
            view_short_name: &view.short_name,
            rows_limit: Some(rows_limit),
            object_filter,
            collection_filter,
            ..Default::default()
        })
        .await
        .map_err(Error::Rows)?;
    Ok(ViewRecords::new(columns, rows))
}

pub(crate) async fn count(
    client: &Client,
    session_id: &str,
    class_id: &str,
    view: &View,
    filter: Option<ReferenceFilter<'_>>,
) -> Result<i64, Error> {
    let (object_filter, collection_filter) = reference_filters(filter);
    client
        .view_data_count_get_cancelable(&ViewDataCountGetCancelable {
            session_id,
            class_id,
            view_short_name: &view.short_name,
            object_filter,
            collection_filter,
            ..Default::default()
        })
        .await
        .map_err(Error::Count)
}

impl ViewRecords {
    fn new(mut columns: Vec<Column>, rows: Vec<Row>) -> Self {
        columns.sort_by_key(|column| column.position);
        let headers: Vec<_> = columns
            .iter()
            .filter(|column| column.is_invisible == Invisible::Visible)
            .map(|column| column.name.clone())
            .collect();
        let rows = rows
            .into_iter()
            .map(|row| {
                let mut cells = vec![String::new(); headers.len()];
                for item in &row.row_item {
                    // C_n is the one-based ordinal among visible columns, not Position.
                    let cell = item
                        .column_name
                        .strip_prefix("C_")
                        .and_then(|ordinal| ordinal.parse::<usize>().ok())
                        .and_then(|ordinal| ordinal.checked_sub(1))
                        .and_then(|index| cells.get_mut(index));
                    if let Some(cell) = cell {
                        cell.clone_from(&item.value);
                    }
                }
                ViewRecord {
                    cells,
                    items: row.row_item,
                }
            })
            .collect();
        Self {
            headers,
            rows,
            columns,
        }
    }

    pub(crate) fn reference_at(
        &self,
        row: usize,
        column: usize,
    ) -> Option<(&str, ReferenceFilter<'_>)> {
        let record = self.rows.get(row)?;
        let metadata = self
            .columns
            .iter()
            .filter(|column| column.is_invisible == Invisible::Visible)
            .nth(column)?;
        let class_id = metadata.target_class_id.as_deref()?;
        if class_id.trim().is_empty() {
            return None;
        }

        // REF ordinals, like C_ ordinals, count only visible columns.
        let reference = record.items.iter().rfind(|item| {
            item.column_name
                .strip_prefix("REF")
                .and_then(|ordinal| ordinal.parse::<usize>().ok())
                == Some(column + 1)
        })?;
        let value = reference.value.trim();
        let filter = if metadata.base == ColumnBase::Collection {
            if value.is_empty() {
                return None;
            }
            ReferenceFilter::Collection(CollectionFilter {
                collection_id: &reference.value,
            })
        } else {
            let object_id = value.parse().ok()?;
            ReferenceFilter::Object(ObjectFilter { object_id })
        };
        Some((class_id, filter))
    }

    pub(crate) fn write_tsv(&self, mut output: impl Write) -> io::Result<()> {
        if !self.headers.is_empty() {
            write_tsv_line(&mut output, &self.headers)?;
            for row in &self.rows {
                write_tsv_line(&mut output, &row.cells)?;
            }
        }
        output.flush()
    }
}

fn write_tsv_line(output: &mut impl Write, cells: &[String]) -> io::Result<()> {
    for (index, cell) in cells.iter().enumerate() {
        if index > 0 {
            output.write_all(b"\t")?;
        }
        output.write_all(single_line(cell).as_bytes())?;
    }
    output.write_all(b"\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_raw_fields_with_their_own_record() {
        let rows = vec![
            Row {
                row_item: vec![
                    RowItem {
                        column_name: "REF5".into(),
                        value: "00123".into(),
                    },
                    RowItem {
                        column_name: "U_2".into(),
                        value: "line 1\nline 2".into(),
                    },
                    RowItem {
                        column_name: "ID".into(),
                        value: "123".into(),
                    },
                ],
            },
            Row {
                row_item: vec![RowItem {
                    column_name: "REF5".into(),
                    value: String::new(),
                }],
            },
        ];

        let records = ViewRecords::new(Vec::new(), rows);

        let fields: Vec<Vec<_>> = records
            .rows
            .iter()
            .map(|row| {
                row.items
                    .iter()
                    .map(|item| (item.column_name.as_str(), item.value.as_str()))
                    .collect()
            })
            .collect();
        assert_eq!(
            fields,
            [
                vec![("REF5", "00123"), ("U_2", "line 1\nline 2"), ("ID", "123")],
                vec![("REF5", "")],
            ]
        );
    }
}
