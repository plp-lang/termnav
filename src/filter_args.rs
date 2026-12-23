use std::str::FromStr;

use as2mca_api::{requests::owned::UserFilter, responses::ColumnBase};
use clap::Args;
use thiserror::Error;

use crate::view_filter::{
    ColumnFilters, Condition, Operator, ViewFilterDraft, supports_case_sensitivity,
};

#[derive(Args, Debug, Default)]
pub(crate) struct FilterArgs {
    /// Условие для видимой колонки (можно повторять).
    ///
    /// Примеры: 'C_2>=100', 'C_3=true', 'C_4 LIKE Иван%', 'C_5 IS NULL'.
    /// Формат даты: ДД/ММ/ГГГГ или ДД/ММ/ГГГГ чч:мм:сс.
    /// Нумерация начинается с C_1. Условия одной колонки используют один оператор и соединяются через ИЛИ; разных колонок — через И.
    #[arg(short, long, value_name = "УСЛОВИЕ")]
    filter: Vec<FilterExpression>,

    /// Учитывать регистр для всех условий колонки STRING или MEMO. Можно повторять.
    #[arg(long, value_name = "C_N", requires = "filter")]
    case_sensitive: Vec<ColumnNumber>,

    /// Дополнительное SQL-условие после WHERE (без слова WHERE).
    #[arg(long, value_name = "УСЛОВИЕ")]
    extra_filter: Option<String>,
}

#[derive(Clone, Copy, Debug)]
struct ColumnNumber(usize);

impl FromStr for ColumnNumber {
    type Err = &'static str;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        input
            .strip_prefix("C_")
            .filter(|digits| digits.bytes().all(|byte| byte.is_ascii_digit()))
            .and_then(|digits| digits.parse::<usize>().ok())
            .and_then(|number| number.checked_sub(1))
            .map(Self)
            .ok_or("Укажите номер видимой колонки, например C_1")
    }
}

#[derive(Clone, Debug)]
struct FilterExpression {
    column: ColumnNumber,
    condition: Condition,
}

impl FromStr for FilterExpression {
    type Err = &'static str;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        let ordinal = input
            .strip_prefix("C_")
            .ok_or("Укажите номер видимой колонки, например C_1")?;
        let digits = ordinal.bytes().take_while(u8::is_ascii_digit).count();
        let (column, rest) = input.split_at(2 + digits);
        let column = column.parse()?;
        let spaced_operator = rest.starts_with(char::is_whitespace);
        let rest = rest.trim_start();
        let (operator, value) = [
            Operator::LessEqual,
            Operator::GreaterEqual,
            Operator::NotEqual,
            Operator::Equal,
            Operator::Less,
            Operator::Greater,
            Operator::NotLike,
            Operator::Like,
            Operator::IsNotNull,
            Operator::IsNull,
        ]
        .into_iter()
        .find_map(|operator| {
            let label = operator.label();
            let (prefix, suffix) = rest.split_at_checked(label.len())?;
            if !prefix.eq_ignore_ascii_case(label) {
                return None;
            }
            let value = if label.starts_with(char::is_alphabetic) && !suffix.is_empty() {
                suffix.strip_prefix(char::is_whitespace)?
            } else if spaced_operator {
                suffix.strip_prefix(char::is_whitespace).unwrap_or(suffix)
            } else {
                suffix
            };
            Some((operator, value))
        })
        .ok_or("Укажите оператор сравнения, например =, >=, LIKE или IS NULL")?;
        if operator.needs_value() && value.is_empty() {
            return Err("Укажите значение условия");
        }
        if !operator.needs_value() && !value.trim().is_empty() {
            return Err("Для проверки на NULL значение не указывается");
        }
        let value = if operator.needs_value() { value } else { "" };
        Ok(Self {
            column,
            condition: Condition::new(operator, value),
        })
    }
}

#[derive(Debug, Error)]
pub(crate) enum Error {
    #[error("В представлении нет видимой колонки C_{0}")]
    UnknownColumn(usize),
    #[error("Для C_{0} используйте один оператор во всех условиях")]
    MixedOperators(usize),
    #[error("Для C_{0} учёт регистра доступен только для STRING и MEMO")]
    UnsupportedCaseSensitivity(usize),
    #[error("Для C_{0} с флагом --case-sensitive укажите условие")]
    MissingCondition(usize),
    #[error("C_{column}, условие {condition}: {message}")]
    InvalidCondition {
        column: usize,
        condition: usize,
        message: &'static str,
    },
}

impl FilterArgs {
    pub(crate) fn is_empty(&self) -> bool {
        self.filter.is_empty() && self.extra_filter.is_none()
    }

    pub(crate) fn resolve(
        &self,
        bases: &[&ColumnBase],
    ) -> Result<(ViewFilterDraft, Option<UserFilter>), Error> {
        let mut columns = ColumnFilters::new(bases.len());
        for expression in &self.filter {
            let index = expression.column.0;
            let filter = columns
                .0
                .get_mut(index)
                .ok_or(Error::UnknownColumn(index + 1))?;
            if filter
                .conditions
                .first()
                .is_some_and(|first| first.operator != expression.condition.operator)
            {
                return Err(Error::MixedOperators(index + 1));
            }
            filter.conditions.push(expression.condition.clone());
        }
        for &ColumnNumber(index) in &self.case_sensitive {
            let base = *bases.get(index).ok_or(Error::UnknownColumn(index + 1))?;
            if !supports_case_sensitivity(base) {
                return Err(Error::UnsupportedCaseSensitivity(index + 1));
            }
            let filter = &mut columns.0[index];
            if filter.conditions.is_empty() {
                return Err(Error::MissingCondition(index + 1));
            }
            filter.case_sensitive = true;
        }
        let draft = ViewFilterDraft {
            columns,
            extra_filter: self.extra_filter.clone().unwrap_or_default(),
            ..Default::default()
        };
        let request = draft
            .user_filter(bases)
            .map_err(|error| Error::InvalidCondition {
                column: error.column + 1,
                condition: error.condition + 1,
                message: error.message,
            })?;
        Ok((draft, request))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spaced_operator_can_be_followed_by_a_literal_equals_sign() {
        let parsed: FilterExpression = "C_1 < =alias".parse().unwrap();
        assert_eq!(parsed.condition, Condition::new(Operator::Less, "=alias"));
    }
}
