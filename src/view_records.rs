use std::io::{self, Write};

use as2mca_api::{
    client::Client,
    error::Error as ApiError,
    requests::ViewDataGetCancelable,
    responses::{Column, Row, View},
};
use thiserror::Error;

use crate::names::single_line;

pub(crate) struct ViewRecords {
    pub(crate) headers: Vec<String>,
    pub(crate) rows: Vec<Vec<String>>,
}

#[derive(Debug, Error)]
pub(crate) enum Error {
    #[error("Не удалось загрузить колонки представления: {0}")]
    Columns(#[source] ApiError),
    #[error("Не удалось загрузить записи представления: {0}")]
    Rows(#[source] ApiError),
}

pub(crate) async fn load(
    client: &Client,
    session_id: &str,
    class_id: &str,
    view: &View,
    rows_limit: i64,
) -> Result<ViewRecords, Error> {
    let columns = client
        .view_columns_get(session_id, view.id)
        .await
        .map_err(Error::Columns)?;
    let rows = client
        .view_data_get_cancelable(&ViewDataGetCancelable {
            session_id,
            class_id,
            view_short_name: &view.short_name,
            rows_limit: Some(rows_limit),
            ..Default::default()
        })
        .await
        .map_err(Error::Rows)?;
    Ok(ViewRecords::new(columns, rows))
}

impl ViewRecords {
    fn new(columns: Vec<Column>, rows: Vec<Row>) -> Self {
        let headers: Vec<_> = columns
            .iter()
            .map(|column| single_line(&column.name).into_owned())
            .collect();
        let rows = rows
            .into_iter()
            .map(|row| {
                let mut values: Vec<_> = row
                    .row_item
                    .into_iter()
                    .take(headers.len())
                    .map(|item| single_line(&item.value).into_owned())
                    .collect();
                values.resize_with(headers.len(), String::new);
                values
            })
            .collect();
        Self { headers, rows }
    }

    pub(crate) fn write_tsv(&self, mut output: impl Write) -> io::Result<()> {
        if !self.headers.is_empty() {
            writeln!(output, "{}", self.headers.join("\t"))?;
            for row in &self.rows {
                writeln!(output, "{}", row.join("\t"))?;
            }
        }
        output.flush()
    }
}
