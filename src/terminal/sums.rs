use as2mca_api::responses::StatisticsOnColumn;

use super::{help, results};
use crate::view_records::ColumnSums;

pub(super) const TITLE: &str = "Подсчёт суммы по колонкам";
pub(super) const STATISTICS_TITLE: &str = "Статистика по колонке";

pub(super) fn sums(ColumnSums { headers, rows }: ColumnSums) -> results::Screen<'static> {
    results::Screen {
        title: TITLE,
        section: help::Section::ColumnSums,
        headers,
        rows,
        empty_message: "Нет результатов",
        footer_status: None,
        references: None,
    }
}

pub(super) fn statistics(statistics: StatisticsOnColumn) -> results::Screen<'static> {
    let headers = ["Среднее", "Минимум", "Максимум", "Сумма", "Количество"];
    let row = [
        statistics.average,
        statistics.minimum,
        statistics.maximum,
        statistics.sum,
        statistics.count,
    ];
    results::Screen {
        title: STATISTICS_TITLE,
        section: help::Section::ColumnStatistics,
        headers: headers.map(String::from).to_vec(),
        rows: vec![row.into_iter().map(Option::unwrap_or_default).collect()],
        empty_message: "Нет результатов",
        footer_status: None,
        references: None,
    }
}
