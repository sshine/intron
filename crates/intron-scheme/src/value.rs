use serde_json::{Map, Value as Json};
use scheme_rs::exceptions::Exception;
use scheme_rs::lists::{Pair, list_to_vec, slice_to_list};
use scheme_rs::records::Embedded;
use scheme_rs::value::{UnpackedValue, Value};
use scheme_rs::vectors::Vector;

/// Convert JSON-shaped data into Scheme values: objects become alists, arrays
/// become proper lists. This is the representation every extension sees.
pub fn json_to_value(json: &Json) -> Value {
    match json {
        Json::Null => Value::null(),
        Json::Bool(value) => Value::from(*value),
        Json::Number(number) => {
            if let Some(value) = number.as_i64() {
                Value::from(value as f64)
            } else if let Some(value) = number.as_u64() {
                Value::from(value as f64)
            } else {
                Value::from(number.as_f64().unwrap_or(0.0))
            }
        }
        Json::String(value) => Value::from(value.clone()),
        Json::Array(values) => {
            let values: Vec<Value> = values.iter().map(json_to_value).collect();
            slice_to_list(&values)
        }
        Json::Object(object) => {
            let pairs: Vec<Value> = object
                .iter()
                .map(|(key, value)| {
                    Value::from(Pair::immutable(
                        Value::from(key.clone()),
                        json_to_value(value),
                    ))
                })
                .collect();
            slice_to_list(&pairs)
        }
    }
}

pub fn values_to_json(values: &[Value]) -> Json {
    match values {
        [] => Json::Null,
        [value] => value_to_json(value),
        values => Json::Array(values.iter().map(value_to_json).collect()),
    }
}

pub fn value_to_json(value: &Value) -> Json {
    match value.clone().unpack() {
        UnpackedValue::Null | UnpackedValue::Undefined => Json::Null,
        UnpackedValue::Boolean(boolean) => Json::Bool(boolean),
        UnpackedValue::Number(number) => f64::try_from(number)
            .map(Json::from)
            .unwrap_or(Json::Null),
        UnpackedValue::Symbol(symbol) => Json::String(symbol.to_str().to_string()),
        UnpackedValue::Pair(_) => {
            let mut items = Vec::new();
            list_to_vec(value, &mut items);
            let mut object = Map::new();
            let mut is_object = true;
            for item in &items {
                let UnpackedValue::Pair(pair) = item.clone().unpack() else {
                    is_object = false;
                    break;
                };
                let (car, cdr) = pair.into();
                let key = match Embedded::<String>::try_from(&car) {
                    Ok(key) => Some((*key).clone()),
                    Err(_) => match car.clone().unpack() {
                        UnpackedValue::Symbol(symbol) => Some(symbol.to_str().to_string()),
                        _ => None,
                    },
                };
                match key {
                    Some(key) => {
                        object.insert(key, value_to_json(&cdr));
                    }
                    None => {
                        is_object = false;
                        break;
                    }
                }
            }
            if is_object {
                Json::Object(object)
            } else {
                Json::Array(items.iter().map(value_to_json).collect())
            }
        }
        UnpackedValue::Record(_) => {
            if let Ok(string) = Embedded::<String>::try_from(value) {
                Json::String((*string).clone())
            } else if let Ok(vector) = Vector::try_from(value) {
                Json::Array(vector.iter().map(|item| value_to_json(&item)).collect())
            } else {
                Json::String(format!("{value:?}"))
            }
        }
        _ => Json::String(format!("{value:?}")),
    }
}

pub fn string_to_value(value: impl Into<String>) -> Value {
    Value::from(value.into())
}

pub fn list_to_value(items: Vec<Value>) -> Value {
    slice_to_list(&items)
}

pub fn vector_to_value(items: Vec<Value>) -> Value {
    Value::from(Vector::from(items))
}

pub fn value_to_string(value: &Value) -> Result<String, Exception> {
    let string = Embedded::<String>::try_from(value)?;
    Ok((*string).clone())
}

pub fn value_to_bool(value: &Value) -> bool {
    bool::from(value.clone())
}

pub fn value_to_f64(value: &Value) -> Option<f64> {
    match value.clone().unpack() {
        UnpackedValue::Number(number) => f64::try_from(number).ok(),
        _ => None,
    }
}
