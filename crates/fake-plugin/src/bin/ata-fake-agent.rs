//! A test agent that ports the fake language's source table.

use std::{env, error::Error, fs, io, path::PathBuf};

use ata_types::json::{digest, parse_strict, serde_json};
use serde_json::{Map, Value, json};

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = env::args_os().skip(1);
    let wrong = match args.next() {
        None => false,
        Some(flag) if flag == "--wrong" && args.next().is_none() => true,
        _ => return Err("usage: ata-fake-agent [--wrong]".into()),
    };
    io::copy(&mut io::stdin().lock(), &mut io::sink())?;
    let unit = env::var("ATA_UNIT")?;
    let workspace = PathBuf::from(
        env::var_os("ATA_TARGET_WORKSPACE").ok_or("ATA_TARGET_WORKSPACE is missing")?,
    );

    let mut source = parse_strict(&fs::read_to_string("fake/units.json")?)?;
    let entry = source["units"]
        .as_array_mut()
        .ok_or("fake/units.json has no units array")?
        .iter_mut()
        .find(|entry| entry["id"] == unit)
        .ok_or("unit not found in fake/units.json")?;
    let cases = entry["cases"]
        .as_array_mut()
        .filter(|cases| !cases.is_empty())
        .ok_or("unit has no cases")?;
    let mut table = Vec::with_capacity(cases.len());
    for (index, case) in cases.iter_mut().enumerate() {
        let args = case
            .as_object_mut()
            .and_then(|fields| fields.remove("args"))
            .ok_or("case has no args")?;
        if index == 0 && wrong {
            let ok = if case["result"].get("ok") == Some(&Value::Null) {
                Value::Bool(true)
            } else {
                Value::Null
            };
            case["result"] = json!({"ok": ok});
        }
        table.push(Value::Object(Map::from_iter([
            ("args".into(), args),
            ("observation".into(), case.take()),
        ])));
    }

    let hash = digest(&unit);
    let name = format!("{}.json", &hash["sha256:".len().."sha256:".len() + 32]);
    let file = fs::File::create(workspace.join(name))?;
    let port = Value::Object(Map::from_iter([
        ("unit".into(), Value::String(unit)),
        ("table".into(), Value::Array(table)),
    ]));
    serde_json::to_writer(file, &port)?;
    Ok(())
}
