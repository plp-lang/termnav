use std::fmt::Write;

use as2mca_api::responses::View;

use crate::{
    view_filter::{Operator, ViewFilterDraft},
    view_records::{ReferenceFilter, default_hint},
};

#[derive(Clone, Copy)]
pub(super) struct Target<'a> {
    pub(super) class_id: &'a str,
    pub(super) view: &'a str,
    pub(super) reference: Option<ReferenceFilter<'a>>,
    pub(super) ambiguous: bool,
    pub(super) view_hint: &'a str,
}

impl<'a> Target<'a> {
    pub(super) fn new(
        class_id: &'a str,
        view: &'a View,
        views: &[View],
        reference: Option<ReferenceFilter<'a>>,
    ) -> Self {
        let name = view.short_name.to_lowercase();
        let ambiguous = views
            .iter()
            .filter(|view| view.short_name.to_lowercase() == name)
            .nth(1)
            .is_some();
        Self {
            class_id,
            view: &view.short_name,
            reference,
            ambiguous,
            view_hint: default_hint(view, ""),
        }
    }

    pub(super) fn commands(self, draft: &ViewFilterDraft) -> String {
        let mut flags = String::new();
        if let Some(reference) = self.reference {
            if let Some(id) = reference.object_id {
                let _ = write!(flags, " --id {id}");
            }
            if let Some(id) = reference.collection_id {
                let separator = if id.starts_with('-') { '=' } else { ' ' };
                let _ = write!(flags, " --collection-id{separator}{}", shell_arg(id));
            }
        }
        for (index, filter) in draft.columns.0.iter().enumerate() {
            let column = format!("C_{}", index + 1);
            for condition in &filter.conditions {
                let label = condition.operator.label();
                let value = &condition.value;
                let expression = match condition.operator {
                    Operator::IsNull | Operator::IsNotNull => format!("{column} {label}"),
                    Operator::Like | Operator::NotLike => format!("{column} {label} {value}"),
                    Operator::Less | Operator::Greater if value.starts_with('=') => {
                        format!("{column} {label} {value}")
                    }
                    _ => format!("{column}{label}{value}"),
                };
                let _ = write!(flags, " -f {}", shell_arg(&expression));
            }
            if filter.case_sensitive && !filter.conditions.is_empty() {
                let _ = write!(flags, " --case-sensitive {column}");
            }
        }
        if !draft.extra_filter.trim().is_empty() {
            let _ = write!(flags, " --extra-filter={}", shell_arg(&draft.extra_filter));
        }
        let mut note = "";
        if !draft.hint.trim().is_empty() {
            if self.view_hint.is_empty() {
                let _ = write!(flags, " --hint={}", shell_arg(&draft.hint));
            } else if draft.hint != self.view_hint {
                note = "\n# Команды используют Hints представления.";
            }
        }
        let class = shell_arg(self.class_id);
        let view = shell_arg(self.view);
        if self.class_id.starts_with('-') || self.view.starts_with('-') {
            format!(
                "termnav tui{flags} -- {class} {view}\ntermnav view{flags} -- {class} {view}{note}"
            )
        } else {
            format!("termnav tui {class} {view}{flags}\ntermnav view {class} {view}{flags}{note}")
        }
    }
}

fn shell_arg(value: &str) -> String {
    if !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
    {
        return value.into();
    }
    if cfg!(windows) {
        powershell_arg(value)
    } else {
        posix_arg(value)
    }
}

fn powershell_arg(value: &str) -> String {
    let literal = powershell_literal(value);
    if !value.contains('"') && !value.ends_with('\\') {
        return literal;
    }
    let legacy = powershell_literal(&windows_command_line_arg(value));
    format!(
        "$(if ((Get-Variable PSNativeCommandArgumentPassing -ValueOnly -ErrorAction Ignore) -in 'Standard','Windows') {{ {literal} }} else {{ {legacy} }})"
    )
}

// Legacy PowerShell forwards native quotes verbatim, so supply the Windows argv quoting ourselves.
fn windows_command_line_arg(value: &str) -> String {
    let mut quoted = String::from("\"");
    let mut backslashes = 0;
    for ch in value.chars() {
        if ch == '\\' {
            backslashes += 1;
            continue;
        }
        if ch == '"' {
            quoted.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
        } else {
            quoted.extend(std::iter::repeat_n('\\', backslashes));
        }
        quoted.push(ch);
        backslashes = 0;
    }
    quoted.extend(std::iter::repeat_n('\\', backslashes * 2));
    quoted.push('"');
    quoted
}

fn powershell_literal(value: &str) -> String {
    if !value.contains(|ch: char| ch.is_control() || matches!(ch, '‘' | '’' | '‚' | '‛')) {
        return format!("'{}'", value.replace('\'', "''"));
    }
    let mut quoted = String::from("\"");
    for ch in value.chars() {
        if ch.is_control() {
            let _ = write!(quoted, "$([char]{})", u32::from(ch));
        } else {
            if matches!(ch, '"' | '“' | '”' | '„' | '‟' | '$' | '`') {
                quoted.push('`');
            }
            quoted.push(ch);
        }
    }
    quoted.push('"');
    quoted
}

fn posix_arg(value: &str) -> String {
    if !value.contains(char::is_control) {
        return format!("'{}'", value.replace('\'', "'\\''"));
    }
    let prefix = value.trim_end_matches('\n');
    let mut quoted = String::from("\"$(printf '%b' '");
    for byte in prefix.bytes() {
        let _ = write!(quoted, "\\0{byte:03o}");
    }
    quoted.push_str("')\"");
    // Command substitution removes trailing newlines; quote them literally.
    if prefix.len() < value.len() {
        quoted.push('\'');
        quoted.push_str(&value[prefix.len()..]);
        quoted.push('\'');
    }
    quoted
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_windows_quoting_preserves_quotes_and_trailing_backslashes() {
        assert_eq!(windows_command_line_arg(r#"C_1=M"ary"#), r#""C_1=M\"ary""#);
        assert_eq!(windows_command_line_arg(r"C_2=A B\"), r#""C_2=A B\\""#);
    }
}
