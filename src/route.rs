//! Filename matching and optional date-subfolder bucketing.

use crate::config::DateSubfolders;
use chrono::{DateTime, Local};
use std::path::Path;

/// True if `keyword` appears in `name` as a whole word (or phrase), ignoring case.
pub fn has_word(name: &str, keyword: &str) -> bool {
    let (name, keyword) = (name.to_lowercase(), keyword.trim().to_lowercase());
    !keyword.is_empty()
        && name.match_indices(&keyword).any(|(i, m)| {
            let before = name[..i].chars().next_back();
            let after = name[i + m.len()..].chars().next();
            !before.is_some_and(char::is_alphanumeric) && !after.is_some_and(char::is_alphanumeric)
        })
}

/// Optional date subfolder (`YYYY` or `YYYY-MM`) derived from a file's modified time.
pub fn date_bucket(path: &Path, mode: DateSubfolders) -> Option<String> {
    if mode == DateSubfolders::None {
        return None;
    }
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let dt: DateTime<Local> = modified.into();
    Some(match mode {
        DateSubfolders::None => return None,
        DateSubfolders::Year => dt.format("%Y").to_string(),
        DateSubfolders::YearMonth => dt.format("%Y-%m").to_string(),
    })
}
