//! Conservative heap-footprint estimates used for bounded in-process DTO
//! admission. These are not RSS measurements (allocators/drivers have overhead).
use serde_json::Value;

pub(crate) fn json(value: &Value) -> usize {
    std::mem::size_of::<Value>().saturating_add(match value {
        Value::String(text) => text.capacity(),
        Value::Array(items) => items
            .capacity()
            .saturating_mul(std::mem::size_of::<Value>())
            .saturating_add(items.iter().map(json).fold(0usize, usize::saturating_add)),
        Value::Object(fields) => fields
            .iter()
            .map(|(key, value)| {
                key.capacity()
                    .saturating_add(json(value))
                    .saturating_add(64)
            })
            .fold(0usize, usize::saturating_add),
        Value::Number(number) => number.to_string().len(),
        _ => 0,
    })
}
