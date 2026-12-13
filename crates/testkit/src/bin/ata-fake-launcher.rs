//! A test launcher that writes a correct or deliberately wrong inc target.

use std::{
    env,
    error::Error,
    fs,
    io::{self, Read},
    path::Path,
};

use ata_types::json::{parse_strict, serde_json::json};

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = env::args_os().skip(1);
    let wrong = match args.next() {
        None => false,
        Some(flag) if flag == "--wrong" && args.next().is_none() => true,
        _ => return Err("usage: ata-fake-launcher [--wrong]".into()),
    };
    let mut input = String::new();
    io::stdin().read_to_string(&mut input)?;
    let request = parse_strict(&input)?;
    if request["schema"] != "urn:ata-protocol:schema:agent-invoke:0" || request["unit"] != "inc" {
        return Err("expected urn:ata-protocol:schema:agent-invoke:0 for inc".into());
    }
    if env::var_os("ATA_UNIT").is_some() || env::var_os("ATA_TARGET_WORKSPACE").is_some() {
        return Err("legacy task environment must not reach the launcher".into());
    }
    let workspace = Path::new(request["workspace"].as_str().ok_or("missing workspace")?);
    if workspace.is_absolute() {
        return Err("expected project-relative workspace".into());
    }
    let mut program = fs::read_to_string("src/subject.py")?;
    if wrong {
        program.push_str(
            "\n_original = inc\ndef inc(n):\n    return None if n == 1 else _original(n)\n",
        );
    }
    fs::write(workspace.join("subject.py"), program)?;
    let transcript = format!("fake-launcher-{}.jsonl", std::process::id());
    fs::write(
        &transcript,
        format!(
            "{}\n",
            json!({"unit": "inc", "wrote": "subject.py", "wrong": wrong})
        ),
    )?;
    println!(
        "{}",
        json!({
            "schema": "urn:ata-protocol:schema:agent-invoke-result:0",
            "outcome": "finished",
            "agent": {"cli": "ata-fake-launcher", "cli_version": env!("CARGO_PKG_VERSION"), "model": "test-script"},
            "transcript": transcript,
        })
    );
    Ok(())
}
