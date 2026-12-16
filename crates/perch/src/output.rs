use chrono::{Local, TimeZone};
use perch_app::wire::Output;
use serde_json::{Map, Value};

use crate::cli::Format;

pub fn time(ms: i64) -> Value {
    Local
        .timestamp_millis_opt(ms)
        .single()
        .map_or(Value::Null, |dt| Value::String(dt.to_rfc3339()))
}

fn text(value: &Value) -> String {
    match value {
        Value::String(s) => s
            .chars()
            .flat_map(|c| match c {
                '\n' => "\\n".chars().collect::<Vec<_>>(),
                '\r' => "\\r".chars().collect(),
                '\t' => "\\t".chars().collect(),
                c if c.is_control() => format!("\\u{:04x}", c as u32).chars().collect(),
                _ => vec![c],
            })
            .collect(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

pub fn raw(mut stdout: String) -> Output {
    if !stdout.is_empty() && !stdout.ends_with('\n') {
        stdout.push('\n');
    }
    Output {
        stdout,
        ..Output::default()
    }
}

pub fn render(format: Format, value: Value) -> anyhow::Result<Output> {
    let rows: Vec<&Value> = match &value {
        Value::Array(a) => a.iter().collect(),
        other => vec![other],
    };
    let fields: Vec<&String> = rows
        .first()
        .and_then(|row| row.as_object())
        .map_or_else(Vec::new, |o| o.keys().collect());
    let cells = |row: &Value| -> Vec<String> {
        if fields.is_empty() {
            return vec![text(row)];
        }
        let empty = Value::Null;
        fields
            .iter()
            .map(|key| text(row.get(*key).unwrap_or(&empty)))
            .collect()
    };

    let output = match format {
        Format::Json => serde_json::to_string_pretty(&value)?,
        Format::Jsonl => {
            let mut encoded = Vec::new();
            for row in rows {
                serde_json::to_writer(&mut encoded, row)?;
                encoded.push(b'\n');
            }
            String::from_utf8(encoded)?
        }
        Format::Plain => rows
            .iter()
            .map(|row| cells(row).join("\t"))
            .collect::<Vec<_>>()
            .join("\n"),
        Format::Csv => {
            let mut writer = csv::Writer::from_writer(Vec::new());
            if !fields.is_empty() {
                writer.write_record(&fields)?;
            }
            for row in rows {
                if let Some(map) = row.as_object() {
                    writer.write_record(fields.iter().map(|key| {
                        map.get(*key)
                            .map(|v| v.as_str().map_or_else(|| text(v), csv_cell))
                            .unwrap_or_default()
                    }))?;
                } else {
                    writer.write_record([row.as_str().map_or_else(|| text(row), csv_cell)])?;
                }
            }
            String::from_utf8(writer.into_inner()?)?
        }
        Format::Table => {
            let cells: Vec<Vec<String>> = rows.iter().map(|row| cells(row)).collect();
            if fields.is_empty() {
                cells
                    .into_iter()
                    .map(|r| r.join(" "))
                    .collect::<Vec<_>>()
                    .join("\n")
            } else {
                let mut widths: Vec<usize> = fields.iter().map(|s| s.chars().count()).collect();
                for row in &cells {
                    for (index, s) in row.iter().enumerate() {
                        widths[index] = widths[index].max(s.chars().count().min(80));
                    }
                }
                let line = |row: &[String]| {
                    row.iter()
                        .zip(&widths)
                        .map(|(s, w)| {
                            let n = s.chars().count();
                            if n > *w {
                                format!(
                                    "{}…",
                                    s.chars().take(w.saturating_sub(1)).collect::<String>()
                                )
                            } else {
                                format!("{s}{}", " ".repeat(w - n))
                            }
                        })
                        .collect::<Vec<_>>()
                        .join("  ")
                        .trim_end()
                        .to_owned()
                };
                std::iter::once(line(&fields.into_iter().cloned().collect::<Vec<_>>()))
                    .chain(cells.iter().map(|row| line(row)))
                    .collect::<Vec<_>>()
                    .join("\n")
            }
        }
    };
    Ok(raw(output))
}

pub fn convert_dates(mut value: Value, keys: &[&str]) -> Value {
    if let Some(obj) = value.as_object_mut() {
        for field in keys {
            if let Some(ms) = obj.get(*field).and_then(Value::as_i64) {
                obj.insert((*field).to_owned(), time(ms));
            }
        }
    }
    value
}

pub fn without(mut value: Value, keys: &[&str]) -> Value {
    if let Some(map) = value.as_object_mut() {
        for key in keys {
            map.remove(*key);
        }
    }
    value
}

pub fn visible_fields(value: &Value, keys: &[&str]) -> Value {
    Value::Object(
        keys.iter()
            .filter_map(|key| value.get(*key).map(|v| ((*key).to_string(), v.clone())))
            .collect::<Map<String, Value>>(),
    )
}

fn csv_cell(value: &str) -> String {
    let trimmed = value.trim_start();
    if trimmed.starts_with(['=', '+', '-', '@']) || value.starts_with(['\t', '\r', '\n']) {
        format!("'{value}")
    } else {
        value.to_owned()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn csv_export_neutralizes_untrusted_formula_cells() {
        use super::*;
        let result = render(
            Format::Csv,
            serde_json::json!([{"title":"  =VALUE(1)","score":-3}]),
        )
        .unwrap();
        assert!(result.stdout.contains("-3,'  =VALUE(1)"));
        let result = render(Format::Json, serde_json::json!({"title":"=VALUE(1)"})).unwrap();
        assert!(result.stdout.contains("\"=VALUE(1)\""));
    }
}
