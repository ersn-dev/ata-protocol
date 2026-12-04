use serde_json::{Map, Value as Json};

pub(crate) fn object<'a>(
    json: &'a Json,
    required: &[&str],
    optional: impl Fn(&str) -> bool,
) -> Result<&'a Map<String, Json>, String> {
    let object = json.as_object().ok_or("expected an object")?;
    if let Some(key) = required.iter().find(|&&key| !object.contains_key(key)) {
        return Err(format!("missing member {key:?}"));
    }
    if let Some(key) = object
        .keys()
        .find(|key| !required.contains(&key.as_str()) && !optional(key))
    {
        return Err(format!("unexpected member {key:?}"));
    }
    Ok(object)
}

pub(crate) fn fields<'a>(
    json: &'a Json,
    required: &[&str],
) -> Result<&'a Map<String, Json>, String> {
    object(json, required, |_| false)
}

pub(crate) fn array(json: &Json) -> Result<&[Json], String> {
    json.as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| "expected an array".into())
}

pub(crate) fn string(json: &Json) -> Result<&str, String> {
    json.as_str().ok_or_else(|| "expected a string".into())
}

pub(crate) fn nonempty(json: &Json) -> Result<&str, String> {
    let text = string(json)?;
    if text.is_empty() {
        return Err("expected a nonempty string".into());
    }
    Ok(text)
}

pub(crate) fn strings(json: &Json) -> Result<Vec<String>, String> {
    array(json)?
        .iter()
        .map(|item| string(item).map(str::to_owned))
        .collect()
}
