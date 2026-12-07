use std::collections::HashSet;

use as2mca_api::responses::Class;

pub(crate) fn merge<'a>(types: &'a [Class], guides: &'a [Class]) -> Vec<&'a Class> {
    let mut seen = HashSet::new();
    types
        .iter()
        .chain(guides)
        .filter(|class| seen.insert(class.id.as_str()))
        .collect()
}
