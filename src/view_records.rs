use std::{
    io::{self, Write},
    time::Duration,
};

use as2mca_api::{
    client::Client,
    error::Error as ApiError,
    requests::{
        CollectionFilter, ObjectFilter, ViewDataCountGetCancelable, ViewDataGetCancelable,
        owned::UserFilter,
    },
    responses::{Column, ColumnBase, Invisible, Row, RowItem, View},
};
use thiserror::Error;

use crate::{
    filter_args::FilterArgs, names::single_line, time_request, view_filter::ColumnFilters,
};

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
pub(crate) struct ReferenceFilter<'a> {
    pub(crate) object_id: Option<i64>,
    pub(crate) collection_id: Option<&'a str>,
}

fn reference_filters(
    filter: Option<ReferenceFilter<'_>>,
) -> (Option<ObjectFilter>, Option<CollectionFilter<'_>>) {
    (
        filter.and_then(|filter| filter.object_id.map(|object_id| ObjectFilter { object_id })),
        filter.and_then(|filter| {
            filter
                .collection_id
                .map(|collection_id| CollectionFilter { collection_id })
        }),
    )
}

#[derive(Debug, Error)]
pub(crate) enum Error {
    #[error("Не удалось загрузить колонки представления: {0}")]
    Columns(#[source] ApiError),
    #[error("Не удалось загрузить записи представления: {0}")]
    Rows(#[source] ApiError),
    #[error("Не удалось подсчитать записи представления: {0}")]
    Count(#[source] ApiError),
    #[error("Некорректный фильтр: {0}")]
    Filter(#[from] crate::filter_args::Error),
}

pub(crate) struct InitialRecords {
    pub(crate) records: ViewRecords,
    pub(crate) elapsed: Duration,
    pub(crate) draft: ColumnFilters,
    pub(crate) request: Option<UserFilter>,
}

pub(crate) async fn load(
    client: &Client,
    session_id: &str,
    class_id: &str,
    view: &View,
    rows_limit: i64,
    reference: Option<ReferenceFilter<'_>>,
    filters: &FilterArgs,
) -> Result<InitialRecords, Error> {
    let (columns, columns_elapsed) = load_columns(client, session_id, view).await?;
    let (draft, request) = if filters.is_empty() {
        (ColumnFilters::default(), None)
    } else {
        let bases: Vec<_> = visible_columns(&columns)
            .map(|column| column.base)
            .collect();
        filters.resolve(&bases)?
    };
    let (rows, rows_elapsed) = load_rows(
        client,
        session_id,
        class_id,
        view,
        rows_limit,
        reference,
        request.as_ref(),
    )
    .await?;
    Ok(InitialRecords {
        records: ViewRecords::new(columns, rows),
        elapsed: columns_elapsed + rows_elapsed,
        draft,
        request,
    })
}

pub(crate) fn visible_columns(columns: &[Column]) -> impl Iterator<Item = &Column> {
    columns
        .iter()
        .filter(|column| column.is_invisible == Invisible::Visible)
}

pub(crate) async fn load_columns(
    client: &Client,
    session_id: &str,
    view: &View,
) -> Result<(Vec<Column>, Duration), Error> {
    let (columns, elapsed) = time_request(client.view_columns_get(session_id, view.id)).await;
    let mut columns = columns.map_err(Error::Columns)?;
    columns.sort_by_key(|column| column.position);
    Ok((columns, elapsed))
}

pub(crate) async fn load_rows(
    client: &Client,
    session_id: &str,
    class_id: &str,
    view: &View,
    rows_limit: i64,
    filter: Option<ReferenceFilter<'_>>,
    user_filter: Option<&UserFilter>,
) -> Result<(Vec<Row>, Duration), Error> {
    let (object_filter, collection_filter) = reference_filters(filter);
    let request = ViewDataGetCancelable {
        session_id,
        class_id,
        view_short_name: &view.short_name,
        rows_limit: Some(rows_limit),
        object_filter,
        collection_filter,
        user_filter: user_filter.map(UserFilter::as_borrowed),
        ..Default::default()
    };
    let (rows, elapsed) = time_request(client.view_data_get_cancelable(&request)).await;
    Ok((rows.map_err(Error::Rows)?, elapsed))
}

pub(crate) async fn count(
    client: &Client,
    session_id: &str,
    class_id: &str,
    view: &View,
    filter: Option<ReferenceFilter<'_>>,
    user_filter: Option<&UserFilter>,
) -> Result<i64, Error> {
    let (object_filter, collection_filter) = reference_filters(filter);
    client
        .view_data_count_get_cancelable(&ViewDataCountGetCancelable {
            session_id,
            class_id,
            view_short_name: &view.short_name,
            object_filter,
            collection_filter,
            user_filter: user_filter.map(UserFilter::as_borrowed),
            ..Default::default()
        })
        .await
        .map_err(Error::Count)
}

impl ViewRecords {
    pub(crate) fn new(columns: Vec<Column>, rows: Vec<Row>) -> Self {
        let headers: Vec<_> = visible_columns(&columns)
            .map(|column| column.name.clone())
            .collect();
        let rows = Self::record_rows(rows, headers.len());
        Self {
            headers,
            rows,
            columns,
        }
    }

    fn record_rows(rows: Vec<Row>, width: usize) -> Vec<ViewRecord> {
        rows.into_iter()
            .map(|row| {
                let mut cells = vec![String::new(); width];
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
            .collect()
    }

    pub(crate) fn set_rows(&mut self, rows: Vec<Row>) {
        self.rows = Self::record_rows(rows, self.headers.len());
    }

    pub(crate) fn cell(&self, row: usize, column: usize) -> Option<&str> {
        let name = format!("C_{}", column + 1);
        self.rows
            .get(row)?
            .items
            .iter()
            .rfind(|item| item.column_name == name)
            .map(|item| item.value.as_str())
    }

    pub(crate) fn reference_at(
        &self,
        row: usize,
        column: usize,
    ) -> Option<(&str, ReferenceFilter<'_>)> {
        let record = self.rows.get(row)?;
        let metadata = visible_columns(&self.columns).nth(column)?;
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
            ReferenceFilter {
                object_id: None,
                collection_id: Some(&reference.value),
            }
        } else {
            let object_id = value.parse().ok()?;
            ReferenceFilter {
                object_id: Some(object_id),
                collection_id: None,
            }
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
