use std::{
    cell::Cell,
    collections::{HashMap, hash_map::Entry},
    time::Duration,
};

use as2mca_api::{
    client::Client,
    error::Error as ApiError,
    requests::{
        ClassFilter, ClassInfo, CollectionFilter, GroupColumn, GroupColumns, ObjectFilter,
        SumColumn, SumColumns, ViewDataCountGetCancelable, ViewDataFilter, ViewDataGetCancelable,
        ViewDataStatisticsOnColumnGetCancelable, ViewDataSumColumnsGetCancelable,
        owned::{ReferencingColumn, ReferencingFilter, UserFilter},
    },
    responses::{Column, ColumnBase, Invisible, Row, RowItem, StatisticsOnColumn, View, ViewData},
};
use bigdecimal::{BigDecimal, RoundingMode, num_bigint::BigInt};
use thiserror::Error;

use crate::{
    filter_args::FilterArgs,
    time_request,
    view_filter::{ViewFilterDraft, decimal},
};

pub(crate) const SYSTEM_COLUMNS: [&str; 2] = ["ID", "CLASS_ID"];

pub(crate) struct RequestFilters {
    pub(crate) user_filter: Option<UserFilter>,
    pub(crate) hint: Option<String>,
    pub(crate) object_id: Option<i64>,
    pub(crate) class_ids: Vec<String>,
}

impl RequestFilters {
    pub(crate) fn new(
        user_filter: Option<UserFilter>,
        hint: &str,
        object_id: Option<i64>,
        class_ids: Vec<String>,
    ) -> Option<Self> {
        let hint = (!hint.trim().is_empty()).then(|| hint.to_owned());
        (user_filter.is_some() || hint.is_some() || object_id.is_some() || !class_ids.is_empty())
            .then_some(Self {
                user_filter,
                hint,
                object_id,
                class_ids,
            })
    }
}

pub(crate) struct ViewRecords {
    pub(crate) headers: Vec<String>,
    pub(crate) rows: Vec<ViewRecord>,
    pub(crate) columns: Vec<Column>,
}

pub(crate) struct ViewRecord {
    pub(crate) cells: Vec<String>,
    pub(crate) items: Vec<RowItem>,
}

impl ViewRecord {
    pub(crate) fn object_id(&self) -> Result<i64, &'static str> {
        self.system_field(SYSTEM_COLUMNS[0])
            .ok_or("В записи отсутствует ID объекта")?
            .parse()
            .map_err(|_| "Некорректный ID объекта")
    }

    pub(crate) fn system_field(&self, name: &str) -> Option<&str> {
        self.items
            .iter()
            .rfind(|item| item.column_name == name)
            .map(|item| item.value.trim())
            .filter(|value| !value.is_empty())
    }
}

impl AsRef<[String]> for ViewRecord {
    fn as_ref(&self) -> &[String] {
        &self.cells
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct ReferenceFilter<'a> {
    pub(crate) object_id: Option<i64>,
    pub(crate) collection_id: Option<&'a str>,
    pub(crate) referencing: Option<Referencing<'a>>,
}

#[derive(Clone, Copy)]
pub(crate) struct Referencing<'a> {
    pub(crate) object_id: i64,
    pub(crate) requisite_qual: &'a str,
}

fn referencing_filter(
    filter: Option<ReferenceFilter<'_>>,
    columns: &[Column],
) -> Result<Option<ReferencingFilter>, Error> {
    let Some(referencing) = filter.and_then(|filter| filter.referencing) else {
        return Ok(None);
    };

    let matches_qual = |column: &Column| {
        column
            .qual
            .as_deref()
            .is_some_and(|qual| qual.trim().starts_with(referencing.requisite_qual))
    };
    let name = if let Some(index) = visible_columns(columns).position(matches_qual) {
        format!("REF{}", index + 1)
    } else if let Some(index) = invisible_columns(columns).position(matches_qual) {
        format!("U_{}", index + 1)
    } else {
        return Err(Error::MissingReferencingColumn(
            referencing.requisite_qual.to_owned(),
        ));
    };

    Ok(Some(ReferencingFilter {
        referencing_object_id: Some(referencing.object_id),
        columns: vec![ReferencingColumn { name: Some(name) }],
    }))
}

fn request_filters<'a>(
    reference: Option<ReferenceFilter<'a>>,
    filters: Option<&'a RequestFilters>,
) -> (
    Option<ObjectFilter>,
    Option<CollectionFilter<'a>>,
    Option<ClassFilter<'a>>,
) {
    let object_id = reference
        .and_then(|reference| reference.object_id)
        .or_else(|| filters.and_then(|filters| filters.object_id));
    let class_filter = filters
        .filter(|filters| !filters.class_ids.is_empty())
        .map(|filters| ClassFilter {
            class_info: filters
                .class_ids
                .iter()
                .map(|class_id| ClassInfo { class_id })
                .collect(),
        });
    (
        object_id.map(|object_id| ObjectFilter { object_id }),
        reference
            .and_then(|reference| reference.collection_id)
            .map(|collection_id| CollectionFilter { collection_id }),
        class_filter,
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
    #[error("Не удалось подсчитать сумму по колонкам: {0}")]
    SumColumns(#[source] ApiError),
    #[error("Не удалось подсчитать сумму по колонкам: {error} · {cleanup}")]
    SumJobCleanup {
        #[source]
        error: ApiError,
        cleanup: Box<Error>,
    },
    #[error("Не удалось получить статистику по колонке: {0}")]
    ColumnStatistics(#[source] ApiError),
    #[error("Не удалось получить статистику по колонке: {error} · {cleanup}")]
    StatisticsJobCleanup {
        #[source]
        error: ApiError,
        cleanup: Box<Error>,
    },
    #[error("Некорректный фильтр: {0}")]
    Filter(#[from] crate::filter_args::Error),
    #[error("В представлении нет видимой колонки ссылки с Qual {0}")]
    MissingReferencingColumn(String),
    #[error("Не удалось удалить серверное задание {0}: {1}")]
    JobDelete(i32, #[source] ApiError),
}

pub(crate) struct InitialRecords {
    pub(crate) records: ViewRecords,
    pub(crate) elapsed: Duration,
    pub(crate) draft: ViewFilterDraft,
    pub(crate) request: Option<RequestFilters>,
}

#[derive(Clone, Copy)]
pub(crate) struct RowOptions<'a> {
    pub(crate) limit: i64,
    pub(crate) default_hint: &'a str,
}

#[derive(Clone, Copy)]
pub(crate) struct RequestSession<'a> {
    pub(crate) client: &'a Client,
    pub(crate) id: &'a str,
    pub(crate) job: Option<&'a Cell<Option<i32>>>,
    pub(crate) default_hint: &'a str,
}

impl RequestSession<'_> {
    async fn wait_for_rows(self, mut data: ViewData) -> Result<Vec<Row>, ApiError> {
        loop {
            if let Some(active_job) = self.job {
                active_job.set(data.job);
            }
            let Some(job) = data.job else {
                return Ok(data.row);
            };
            wait_for_view_job(job, data.next_ping_timeout).await?;
            data = self.client.view_data_job_ping(self.id, job).await?;
        }
    }

    async fn delete_active_job(self) -> Result<(), Error> {
        if let Some(job_cell) = self.job
            && let Some(job) = job_cell.get()
        {
            self.client
                .view_data_job_delete(self.id, job)
                .await
                .map_err(|error| Error::JobDelete(job, error))?;
            job_cell.set(None);
        }
        Ok(())
    }
}

pub(crate) fn default_hint<'a>(view: &'a View, global: &'a str) -> &'a str {
    view.hints
        .as_deref()
        .filter(|hint| !hint.trim().is_empty())
        .unwrap_or(global)
}

pub(crate) async fn load(
    session: RequestSession<'_>,
    class_id: &str,
    view: &View,
    rows_limit: i64,
    reference: Option<ReferenceFilter<'_>>,
    filters: &FilterArgs,
) -> Result<InitialRecords, Error> {
    let (columns, columns_elapsed) = load_columns(session.client, session.id, view).await?;
    let (draft, request) = if filters.is_empty() {
        (ViewFilterDraft::default(), None)
    } else {
        let bases: Vec<_> = visible_columns(&columns)
            .map(|column| &column.base)
            .collect();
        let (draft, user_filter) = filters.resolve(&bases)?;
        let request = RequestFilters::new(user_filter, &draft.hint, None, Vec::new());
        (draft, request)
    };
    let (rows, rows_elapsed) = load_rows(
        session,
        class_id,
        view,
        rows_limit,
        reference,
        request.as_ref(),
        &columns,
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

pub(crate) fn invisible_columns(columns: &[Column]) -> impl Iterator<Item = &Column> {
    columns
        .iter()
        .filter(|column| column.is_invisible == Invisible::Invisible)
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
    session: RequestSession<'_>,
    class_id: &str,
    view: &View,
    rows_limit: i64,
    filter: Option<ReferenceFilter<'_>>,
    filters: Option<&RequestFilters>,
    columns: &[Column],
) -> Result<(Vec<Row>, Duration), Error> {
    let (object_filter, collection_filter, class_filter) = request_filters(filter, filters);
    let referencing = referencing_filter(filter, columns)?;
    let request = ViewDataGetCancelable {
        session_id: session.id,
        class_id,
        view_short_name: &view.short_name,
        hint: Some(
            filters
                .and_then(|filters| filters.hint.as_deref())
                .unwrap_or_else(|| default_hint(view, session.default_hint)),
        ),
        rows_limit: Some(rows_limit),
        object_filter,
        collection_filter,
        class_filter,
        referencing_filter: referencing.as_ref().map(ReferencingFilter::as_borrowed),
        user_filter: filters
            .and_then(|filters| filters.user_filter.as_ref())
            .map(UserFilter::as_borrowed),
        ..Default::default()
    };
    let (rows, elapsed) = time_request(async {
        let data = session.client.view_data_get_cancelable(&request).await?;
        session.wait_for_rows(data).await
    })
    .await;
    if rows.is_err() && referencing.is_some() {
        session.delete_active_job().await?;
    }
    Ok((rows.map_err(Error::Rows)?, elapsed))
}

pub(crate) async fn count(
    session: RequestSession<'_>,
    class_id: &str,
    view: &View,
    filter: Option<ReferenceFilter<'_>>,
    filters: Option<&RequestFilters>,
    columns: &[Column],
) -> Result<i64, Error> {
    let (object_filter, collection_filter, class_filter) = request_filters(filter, filters);
    let referencing = referencing_filter(filter, columns)?;
    let mut count = session
        .client
        .view_data_count_get_cancelable(&ViewDataCountGetCancelable {
            session_id: session.id,
            class_id,
            view_short_name: &view.short_name,
            object_filter,
            collection_filter,
            class_filter,
            referencing_filter: referencing.as_ref().map(ReferencingFilter::as_borrowed),
            user_filter: filters
                .and_then(|filters| filters.user_filter.as_ref())
                .map(UserFilter::as_borrowed),
            ..Default::default()
        })
        .await
        .map_err(Error::Count)?;
    loop {
        if let Some(active_job) = session.job {
            active_job.set(count.job);
        }
        let Some(job) = count.job else {
            break;
        };
        wait_for_view_job(job, count.next_ping_timeout)
            .await
            .map_err(Error::Count)?;
        count = session
            .client
            .view_data_count_job_ping(session.id, job)
            .await
            .map_err(Error::Count)?;
    }
    count.value.ok_or_else(|| {
        Error::Count(ApiError::UnexpectedResponse {
            expected: "CountCancelable with Value".into(),
            actual: "CountCancelable without Value or Job".into(),
        })
    })
}

pub(crate) struct ColumnSums {
    pub(crate) headers: Vec<String>,
    pub(crate) rows: Vec<Vec<String>>,
}

const STATISTICS_PRECISION: u8 = 2;

pub(crate) async fn column_statistics(
    session: RequestSession<'_>,
    class_id: &str,
    view: &View,
    reference: Option<ReferenceFilter<'_>>,
    filters: Option<&RequestFilters>,
    columns: &[Column],
    selection: (&str, usize),
) -> Result<StatisticsOnColumn, Error> {
    let (row_class_id, column) = selection;
    let column_name = format!("C_{}", column + 1);
    let precision = STATISTICS_PRECISION.to_string();
    let (object_filter, collection_filter, _) = request_filters(reference, filters);
    let referencing = referencing_filter(reference, columns)?;
    let request = ViewDataStatisticsOnColumnGetCancelable {
        session_id: Some(session.id),
        class_id: Some(class_id),
        view_short_name: Some(&view.short_name),
        column_name: Some(&column_name),
        precision: Some(&precision),
        object_filter,
        collection_filter,
        class_filter: Some(ClassFilter {
            class_info: vec![ClassInfo {
                class_id: row_class_id,
            }],
        }),
        referencing_filter: referencing.as_ref().map(ReferencingFilter::as_borrowed),
        user_filter: filters
            .and_then(|filters| filters.user_filter.as_ref())
            .map(UserFilter::as_borrowed),
        ..Default::default()
    };
    let mut data = session
        .client
        .view_data_statistics_on_column_get_cancelable(&request)
        .await
        .map_err(Error::ColumnStatistics)?;
    loop {
        if let Some(active_job) = session.job {
            active_job.set(data.job);
        }
        let Some(job) = data.job else {
            return Ok(StatisticsOnColumn {
                average: data.average,
                minimum: data.minimum,
                maximum: data.maximum,
                sum: data.sum,
                count: data.count,
            });
        };
        let next = async {
            wait_for_view_job(job, data.next_ping_timeout).await?;
            session
                .client
                .view_data_statistics_on_column_job_ping(session.id, job)
                .await
        }
        .await;
        data = match next {
            Ok(data) => data,
            Err(error) => {
                return Err(match session.delete_active_job().await {
                    Ok(()) => Error::ColumnStatistics(error),
                    Err(cleanup) => Error::StatisticsJobCleanup {
                        error,
                        cleanup: Box::new(cleanup),
                    },
                });
            }
        };
    }
}

pub(crate) fn local_column_statistics<'a>(
    cells: impl Iterator<Item = &'a str>,
) -> StatisticsOnColumn {
    let mut numbers = cells.filter_map(|cell| {
        let value = decimal(cell.trim())?.parse::<BigDecimal>().ok()?;
        // Bound scientific-notation expansion well beyond the database's numeric range.
        (value.fractional_digit_count().unsigned_abs() <= 1024).then_some(value)
    });
    let Some(first) = numbers.next() else {
        return StatisticsOnColumn {
            average: None,
            minimum: None,
            maximum: None,
            sum: None,
            count: Some("0".into()),
        };
    };
    let mut sum = first.clone();
    let mut minimum = first.clone();
    let mut maximum = first;
    let mut count = 1usize;
    for value in numbers {
        sum += &value;
        count += 1;
        if value < minimum {
            minimum = value;
        } else if value > maximum {
            maximum = value;
        }
    }
    let scale = i64::from(STATISTICS_PRECISION);
    let format = |value: &BigDecimal| {
        value
            .with_scale_round(scale, RoundingMode::HalfUp)
            .to_plain_string()
    };
    // One extra decimal place is enough to decide which way to round the average.
    let (sum_units, _) = sum.with_scale(scale + 1).into_bigint_and_scale();
    let average = BigDecimal::new(sum_units / BigInt::from(count), scale + 1);
    StatisticsOnColumn {
        average: Some(format(&average)),
        minimum: Some(format(&minimum)),
        maximum: Some(format(&maximum)),
        sum: Some(format(&sum)),
        count: Some(count.to_string()),
    }
}

pub(crate) struct SumSelection<'a> {
    pub(crate) class_id: &'a str,
    pub(crate) columns: &'a [usize],
}

pub(crate) async fn sum_columns(
    session: RequestSession<'_>,
    class_id: &str,
    view: &View,
    reference: Option<ReferenceFilter<'_>>,
    filters: Option<&RequestFilters>,
    columns: &[Column],
    selection: SumSelection<'_>,
) -> Result<ColumnSums, Error> {
    let visible: Vec<_> = visible_columns(columns).collect();
    let mut sum_numbers = 0..;
    let mut group_numbers = 0..;
    let selected: Vec<_> = selection
        .columns
        .iter()
        .filter_map(|&index| {
            let column = visible.get(index)?;
            let alias = if column.base == ColumnBase::Number {
                format!("SU{}", sum_numbers.next()?)
            } else {
                format!("G{}", group_numbers.next()?)
            };
            // The view data identifiers follow visible column order, independent of Position.
            Some((format!("C_{}", index + 1), alias, *column))
        })
        .collect();
    let mut sums = Vec::new();
    let mut groups = Vec::new();
    for (name, alias, column) in &selected {
        if column.base == ColumnBase::Number {
            sums.push(SumColumn {
                name_in_view: Some(name),
                name_in_select: Some(alias),
                precision: Some("2"),
            });
        } else {
            groups.push(GroupColumn {
                name_in_view: Some(name),
                name_in_select: Some(alias),
            });
        }
    }
    let (object_filter, collection_filter, _) = request_filters(reference, filters);
    let class_filter = ClassFilter {
        class_info: vec![ClassInfo {
            class_id: selection.class_id,
        }],
    };
    let referencing = referencing_filter(reference, columns)?;
    let referencing_filter = referencing.as_ref().map(ReferencingFilter::as_borrowed);
    let user_filter = filters
        .and_then(|filters| filters.user_filter.as_ref())
        .map(UserFilter::as_borrowed);
    let group_by = groups
        .iter()
        .filter_map(|column| column.name_in_view)
        .collect::<Vec<_>>()
        .join(", ");
    let request = ViewDataSumColumnsGetCancelable {
        session_id: Some(session.id),
        class_id: Some(class_id),
        view_short_name: Some(&view.short_name),
        group_by: (!group_by.is_empty()).then_some(group_by.as_str()),
        filter: Some(ViewDataFilter {
            object_filter,
            collection_filter,
            class_filter: Some(class_filter),
            referencing_filter,
            user_filter,
            ..Default::default()
        }),
        sum_columns: (!sums.is_empty()).then_some(SumColumns { columns: sums }),
        group_columns: (!groups.is_empty()).then_some(GroupColumns { columns: groups }),
        ..Default::default()
    };
    let data = session
        .client
        .view_data_sum_columns_get_cancelable(&request)
        .await
        .map_err(Error::SumColumns)?;
    let rows = match session.wait_for_rows(data).await {
        Ok(rows) => rows,
        Err(error) => {
            let error = match session.delete_active_job().await {
                Ok(()) => Error::SumColumns(error),
                Err(cleanup) => Error::SumJobCleanup {
                    error,
                    cleanup: Box::new(cleanup),
                },
            };
            return Err(error);
        }
    };

    let mut headers: Vec<_> = selected
        .iter()
        .map(|(_, _, column)| column.name.clone())
        .collect();
    let mut indices: HashMap<_, _> = selected
        .into_iter()
        .enumerate()
        .map(|(index, (_, alias, _))| (alias, index))
        .collect();
    let mut result_rows = Vec::with_capacity(rows.len());
    for row in rows {
        let mut cells = vec![String::new(); headers.len()];
        for item in row.row_item {
            let index = match indices.entry(item.column_name) {
                Entry::Occupied(entry) => *entry.get(),
                Entry::Vacant(entry) => {
                    let index = headers.len();
                    let header = match entry.key().as_str() {
                        "CNT" => "Число записей".to_owned(),
                        _ => entry.key().clone(),
                    };
                    headers.push(header);
                    cells.push(String::new());
                    *entry.insert(index)
                }
            };
            cells[index] = item.value;
        }
        result_rows.push(cells);
    }
    for row in &mut result_rows {
        row.resize_with(headers.len(), String::new);
    }
    Ok(ColumnSums {
        headers,
        rows: result_rows,
    })
}

async fn wait_for_view_job(job: i32, next_ping_timeout: Option<i32>) -> Result<(), ApiError> {
    let millis = next_ping_timeout
        .and_then(|timeout| u64::try_from(timeout).ok())
        .ok_or_else(|| ApiError::UnexpectedResponse {
            expected: "non-negative NextPingTimeout".into(),
            actual: format!("Job={job}, NextPingTimeout={next_ping_timeout:?}"),
        })?;
    tokio::time::sleep(Duration::from_millis(millis)).await;
    Ok(())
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
                collection_id: Some(&reference.value),
                ..Default::default()
            }
        } else {
            let object_id = value.parse().ok()?;
            ReferenceFilter {
                object_id: Some(object_id),
                ..Default::default()
            }
        };
        Some((class_id, filter))
    }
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
