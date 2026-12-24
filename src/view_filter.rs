use as2mca_api::{
    requests::owned::{
        CaseInsensitiveFilter, DateFilter, Filter, RoundFilter, SimpleFilter, UserFilter,
    },
    responses::ColumnBase,
};

pub(crate) fn supports_case_sensitivity(base: &ColumnBase) -> bool {
    matches!(base, ColumnBase::String | ColumnBase::Memo)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Operator {
    #[default]
    Equal,
    NotEqual,
    Less,
    Greater,
    LessEqual,
    GreaterEqual,
    Like,
    NotLike,
    IsNull,
    IsNotNull,
}

impl Operator {
    pub(crate) fn default_for(base: &ColumnBase) -> Self {
        match base {
            ColumnBase::Boolean | ColumnBase::Date | ColumnBase::Number => Self::Equal,
            _ => Self::Like,
        }
    }

    pub(crate) fn choices(base: &ColumnBase) -> &'static [Self] {
        use Operator::*;
        match base {
            ColumnBase::Boolean => &[Equal, IsNull, IsNotNull],
            ColumnBase::Date | ColumnBase::Number => &[
                Less,
                Greater,
                LessEqual,
                GreaterEqual,
                Equal,
                NotEqual,
                IsNull,
                IsNotNull,
            ],
            _ => &[
                Like,
                NotLike,
                Less,
                Greater,
                LessEqual,
                GreaterEqual,
                Equal,
                NotEqual,
                IsNull,
                IsNotNull,
            ],
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Equal => "=",
            Self::NotEqual => "!=",
            Self::Less => "<",
            Self::Greater => ">",
            Self::LessEqual => "<=",
            Self::GreaterEqual => ">=",
            Self::Like => "LIKE",
            Self::NotLike => "NOT LIKE",
            Self::IsNull => "IS NULL",
            Self::IsNotNull => "IS NOT NULL",
        }
    }

    pub(crate) fn needs_value(self) -> bool {
        !matches!(self, Self::IsNull | Self::IsNotNull)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Condition {
    pub(crate) operator: Operator,
    pub(crate) value: String,
}

impl Condition {
    pub(crate) fn new(operator: Operator, value: impl Into<String>) -> Self {
        Self {
            operator,
            value: value.into(),
        }
    }

    pub(crate) fn is_active(&self) -> bool {
        !self.operator.needs_value() || !self.value.is_empty()
    }

    pub(crate) fn from_cell(base: &ColumnBase, value: Option<&str>) -> Option<Self> {
        let Some(value) = value else {
            return Some(Self::new(Operator::IsNull, ""));
        };
        if value.is_empty() {
            return None;
        }
        let value = match base {
            ColumnBase::Boolean if value.eq_ignore_ascii_case("true") || value == "1" => {
                "true".into()
            }
            ColumnBase::Boolean if value.eq_ignore_ascii_case("false") || value == "0" => {
                "false".into()
            }
            ColumnBase::Date => oracle_date_from_cell(value),
            _ => value.into(),
        };
        // A value copied from a record is literal, even if it contains LIKE wildcards.
        Some(Self::new(Operator::Equal, value))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ColumnFilter {
    pub(crate) conditions: Vec<Condition>,
    pub(crate) case_sensitive: bool,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ColumnFilters(pub(crate) Vec<ColumnFilter>);

#[derive(Clone, Debug, Default)]
pub(crate) struct ViewFilterDraft {
    pub(crate) columns: ColumnFilters,
    pub(crate) extra_filter: String,
    pub(crate) hint: String,
}

impl ViewFilterDraft {
    pub(crate) fn user_filter(
        &self,
        bases: &[&ColumnBase],
    ) -> Result<Option<UserFilter>, InvalidCondition> {
        let mut user_filter = self.columns.to_request(bases)?;
        if !self.extra_filter.trim().is_empty() {
            user_filter
                .get_or_insert_with(|| UserFilter {
                    extra_filter: None,
                    filters: Vec::new(),
                })
                .extra_filter = Some(self.extra_filter.clone());
        }
        Ok(user_filter)
    }
}

#[derive(Debug)]
pub(crate) struct InvalidCondition {
    pub(crate) column: usize,
    pub(crate) condition: usize,
    pub(crate) message: &'static str,
}

impl ColumnFilters {
    pub(crate) fn new(columns: usize) -> Self {
        Self(vec![ColumnFilter::default(); columns])
    }

    pub(crate) fn to_request(
        &self,
        bases: &[&ColumnBase],
    ) -> Result<Option<UserFilter>, InvalidCondition> {
        let mut filters = Vec::new();
        for (column, (filter, &base)) in self.0.iter().zip(bases).enumerate() {
            let use_simple_filter = filter.case_sensitive || !supports_case_sensitivity(base);
            let mut alternatives = Vec::new();
            for (index, condition) in filter.conditions.iter().enumerate() {
                let operator = condition.operator;
                if !condition.is_active() {
                    continue;
                }
                let value = normalize(condition, base).map_err(|message| InvalidCondition {
                    column,
                    condition: index,
                    message,
                })?;
                let column_name = format!("C_{}", column + 1);
                let operator_name = operator.label().into();
                alternatives.push(match base {
                    ColumnBase::Number => Filter::Round(RoundFilter {
                        column_name,
                        operator: operator_name,
                        precision: value.as_ref().map(|_| "2".into()),
                        value,
                    }),
                    ColumnBase::Date => Filter::Date(DateFilter {
                        column_name,
                        operator: operator_name,
                        format: value.as_ref().map(|value| {
                            if value.contains(' ') {
                                "DD/MM/YYYY HH24:MI:SS".into()
                            } else {
                                "DD/MM/YYYY".into()
                            }
                        }),
                        value,
                    }),
                    _ if use_simple_filter => Filter::Simple(SimpleFilter {
                        column_name,
                        operator: operator_name,
                        value,
                    }),
                    _ => Filter::CaseInsensitive(CaseInsensitiveFilter {
                        column_name,
                        operator: operator_name,
                        value: value.map(|value| value.to_uppercase()),
                    }),
                });
            }
            if let Some(filter) = group(alternatives, Filter::Or) {
                filters.push(filter);
            }
        }
        Ok((!filters.is_empty()).then_some(UserFilter {
            extra_filter: None,
            filters: vec![Filter::And(filters)],
        }))
    }
}

fn group(mut filters: Vec<Filter>, combine: fn(Vec<Filter>) -> Filter) -> Option<Filter> {
    match filters.len() {
        0 => None,
        1 => filters.pop(),
        _ => Some(combine(filters)),
    }
}

fn normalize(condition: &Condition, base: &ColumnBase) -> Result<Option<String>, &'static str> {
    if !Operator::choices(base).contains(&condition.operator) {
        return Err("Оператор недоступен для этого типа колонки");
    }
    if !condition.operator.needs_value() {
        return Ok(None);
    }
    let value = condition.value.as_str();
    let normalized = match base {
        ColumnBase::Boolean => match value.trim() {
            "true" => "1".into(),
            "false" => "0".into(),
            _ => return Err("Выберите «Да», «Нет» или «Без условия»"),
        },
        ColumnBase::Date if valid_date(value) => value.into(),
        ColumnBase::Date => return Err("Введите дату: ДД/ММ/ГГГГ [чч:мм:сс]"),
        ColumnBase::Number => decimal(value.trim()).ok_or("Введите число, например 20.5")?,
        _ => condition.value.clone(),
    };
    Ok(Some(normalized))
}

pub(crate) fn decimal(value: &str) -> Option<String> {
    let normalized = value.replace(',', ".");
    let (mantissa, exponent) = normalized
        .split_once(['e', 'E'])
        .unwrap_or((&normalized, "0"));
    let digits = mantissa.strip_prefix(['+', '-']).unwrap_or(mantissa);
    let (integer, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    let exponent = exponent.strip_prefix(['+', '-']).unwrap_or(exponent);
    let valid = !(integer.is_empty() && fraction.is_empty())
        && !exponent.is_empty()
        && integer
            .bytes()
            .chain(fraction.bytes())
            .chain(exponent.bytes())
            .all(|byte| byte.is_ascii_digit());
    valid.then_some(normalized)
}

fn valid_date(value: &str) -> bool {
    let (date, time) = value.split_once(' ').unwrap_or((value, "00:00:00"));
    let (Some([day, month, year]), Some([hour, minute, second])) = (
        date_parts(date, '/', [2, 2, 4]),
        date_parts(time, ':', [2, 2, 2]),
    ) else {
        return false;
    };
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400)) => {
            29
        }
        2 => 28,
        _ => return false,
    };
    year > 0 && (1..=days).contains(&day) && hour < 24 && minute < 60 && second < 60
}

fn date_parts(value: &str, separator: char, widths: [usize; 3]) -> Option<[u16; 3]> {
    let mut parts = value.split(separator);
    let mut result = [0; 3];
    for (number, width) in result.iter_mut().zip(widths) {
        let part = parts.next()?;
        if part.len() != width || !part.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        *number = part.parse().ok()?;
    }
    parts.next().is_none().then_some(result)
}

fn oracle_date_from_cell(value: &str) -> String {
    let (date, time) = value.split_once(['T', ' ']).unwrap_or((value, ""));
    let (day, month, year) = if let Some([year, month, day]) = date_parts(date, '-', [4, 2, 2]) {
        (day, month, year)
    } else if let Some([day, month, year]) = date_parts(date, '.', [2, 2, 4]) {
        (day, month, year)
    } else {
        return value.into();
    };
    let mut oracle = format!("{day:02}/{month:02}/{year:04}");
    if let Some(time) = time.get(..8) {
        oracle.push(' ');
        oracle.push_str(time);
    }
    if valid_date(&oracle) {
        oracle
    } else {
        value.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use as2mca_api::requests::ViewDataGetCancelable;

    #[test]
    fn serializes_and_of_column_or_groups() {
        let unknown = quick_xml::de::from_str::<as2mca_api::responses::Column>(
            r#"<Column Name="Future" Width="12" Align="0" Position="5" Qual="FUTURE" Alias="C_FUTURE" Base="FUTURE_TYPE" IsSizeable="1" IsInvisible="0" AbilityPerformOperation="false"/>"#,
        )
        .unwrap();
        let columns = [
            &ColumnBase::String,
            &ColumnBase::Number,
            &ColumnBase::Reference,
            &ColumnBase::Memo,
            &unknown.base,
        ];
        let mut draft = ColumnFilters::new(columns.len());
        draft.0[0].conditions = vec![
            Condition::new(Operator::Like, "а&%"),
            Condition::new(Operator::Equal, "б"),
        ];
        draft.0[1].conditions = vec![Condition::new(Operator::Less, "9007199254740993,5")];
        draft.0[2].conditions = vec![Condition::new(Operator::Equal, "Link text")];
        draft.0[3].conditions = vec![Condition::new(Operator::Equal, "Memo text")];
        draft.0[4].conditions = vec![Condition::new(Operator::Equal, "Mixed case")];
        let filter = draft.to_request(&columns).unwrap().unwrap();
        let xml = quick_xml::se::to_string(&ViewDataGetCancelable {
            user_filter: Some(filter.as_borrowed()),
            ..Default::default()
        })
        .unwrap();
        assert!(
            xml.contains(concat!(
                "<UserFilter><AND><OR>",
                "<CaseInsensitiveFilter ColumnName=\"C_1\" Operator=\"LIKE\" Value=\"А&amp;%\"/>",
                "<CaseInsensitiveFilter ColumnName=\"C_1\" Operator=\"=\" Value=\"Б\"/></OR>",
                "<RoundFilter ColumnName=\"C_2\" Operator=\"&lt;\" Value=\"9007199254740993.5\" Precision=\"2\"/>",
                "<SimpleFilter ColumnName=\"C_3\" Operator=\"=\" Value=\"Link text\"/>",
                "<CaseInsensitiveFilter ColumnName=\"C_4\" Operator=\"=\" Value=\"MEMO TEXT\"/>",
                "<SimpleFilter ColumnName=\"C_5\" Operator=\"=\" Value=\"Mixed case\"/>",
                "</AND></UserFilter>"
            )),
            "{xml}"
        );
    }

    #[test]
    fn empty_and_null_values_are_distinct() {
        let columns = [&ColumnBase::Boolean];
        let mut draft = ColumnFilters::new(1);
        draft.0[0].conditions = vec![Condition::new(Operator::Equal, "")];
        assert!(draft.to_request(&columns).unwrap().is_none());
        for (operator, label) in [
            (Operator::IsNull, "IS NULL"),
            (Operator::IsNotNull, "IS NOT NULL"),
        ] {
            draft.0[0].conditions = vec![Condition::new(operator, "true")];
            let filter = draft.to_request(&columns).unwrap().unwrap();
            let xml = quick_xml::se::to_string(&filter.as_borrowed()).unwrap();
            assert!(
                xml.contains(&format!(
                    "<SimpleFilter ColumnName=\"C_1\" Operator=\"{label}\"/>"
                )),
                "{xml}"
            );
        }
    }

    #[test]
    fn boolean_equality_serializes_numeric_values() {
        let columns = [&ColumnBase::Boolean];
        let mut draft = ColumnFilters::new(1);
        for (value, expected) in [("true", "1"), ("false", "0")] {
            draft.0[0].conditions = vec![Condition::new(Operator::Equal, value)];
            let filter = draft.to_request(&columns).unwrap().unwrap();
            let xml = quick_xml::se::to_string(&filter.as_borrowed()).unwrap();
            assert!(
                xml.contains(&format!(
                    "<SimpleFilter ColumnName=\"C_1\" Operator=\"=\" Value=\"{expected}\"/>"
                )),
                "{xml}"
            );
        }
    }

    #[test]
    fn validates_calendar_dates() {
        let columns = [&ColumnBase::Date];
        let mut draft = ColumnFilters::new(1);
        for date in [
            "31/02/2026",
            "29/02/2026",
            "29/02/2024 24:00:00",
            "29.02.2024",
            "2024-02-29",
            "29/02/2024 12:30",
            "29/02/2024 ",
            " 29/02/2024 12:30:45",
        ] {
            draft.0[0].conditions = vec![Condition::new(Operator::Equal, date)];
            assert!(draft.to_request(&columns).is_err(), "{date}");
        }
    }

    #[test]
    fn serializes_date_filter_with_format_matching_the_value() {
        let mut draft = ColumnFilters::new(1);
        for (date, format) in [
            ("29/02/2024", "DD/MM/YYYY"),
            ("29/02/2024 12:30:45", "DD/MM/YYYY HH24:MI:SS"),
        ] {
            draft.0[0].conditions = vec![Condition::new(Operator::Equal, date)];
            let filter = draft.to_request(&[&ColumnBase::Date]).unwrap().unwrap();
            let xml = quick_xml::se::to_string(&filter.as_borrowed()).unwrap();
            assert!(
                xml.contains(&format!(
                    r#"<DateFilter ColumnName="C_1" Operator="=" Value="{date}" Format="{format}"/>"#
                )),
                "{xml}"
            );
        }
    }

    #[test]
    fn copies_dates_from_cells_in_filter_format() {
        for (cell, expected) in [
            ("2024-02-29", "29/02/2024"),
            ("2024-02-29T12:30:45.123", "29/02/2024 12:30:45"),
            ("29.02.2024 12:30:45", "29/02/2024 12:30:45"),
        ] {
            assert_eq!(
                Condition::from_cell(&ColumnBase::Date, Some(cell)),
                Some(Condition::new(Operator::Equal, expected))
            );
        }
    }

    #[test]
    fn serializes_number_and_date_null_checks_without_a_value() {
        let mut draft = ColumnFilters::new(2);
        draft.0[0].conditions = vec![Condition::new(Operator::IsNull, "")];
        draft.0[1].conditions = vec![Condition::new(Operator::IsNotNull, "")];
        let filter = draft
            .to_request(&[&ColumnBase::Number, &ColumnBase::Date])
            .unwrap()
            .unwrap();
        let xml = quick_xml::se::to_string(&filter.as_borrowed()).unwrap();
        assert!(
            xml.contains(concat!(
                r#"<RoundFilter ColumnName="C_1" Operator="IS NULL"/>"#,
                r#"<DateFilter ColumnName="C_2" Operator="IS NOT NULL"/>"#
            )),
            "{xml}"
        );
    }
}
