//! A test agent that writes a correct or deliberately wrong inc port.

use std::{env, error::Error, fs, io, path::PathBuf};

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = env::args_os().skip(1);
    let wrong = match args.next() {
        None => false,
        Some(flag) if flag == "--wrong" && args.next().is_none() => true,
        _ => return Err("usage: ata-fake-agent [--wrong]".into()),
    };
    io::copy(&mut io::stdin().lock(), &mut io::sink())?;
    if env::var("ATA_UNIT")? != "inc" {
        return Err("expected inc unit".into());
    }
    let workspace = PathBuf::from(
        env::var_os("ATA_TARGET_WORKSPACE").ok_or("ATA_TARGET_WORKSPACE is missing")?,
    );
    let mut program = fs::read_to_string("src/subject.py")?;
    if wrong {
        program.push_str(
            "\n_original = inc\ndef inc(n):\n    return None if n == 1 else _original(n)\n",
        );
    }
    fs::write(workspace.join("subject.py"), program)?;
    Ok(())
}
