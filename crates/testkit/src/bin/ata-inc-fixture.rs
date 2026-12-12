//! Prepare a small checkpoint of the `inc` fixture project (recorded baseline, no agent run), without copying ATA state.

use std::{env, error::Error, fs, io, path::PathBuf, process::Command};

use ata_testkit::{INC_PROGRAM, install_test_tool};

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    match args.as_slice() {
        [flag, tool] if flag == "--install-tool" => {
            fs::create_dir(tool)?;
            install_test_tool(tool.into(), &[-1, 1], &["result"]);
        }
        [] => checkpoint()?,
        _ => return Err("usage: ata-inc-fixture [--install-tool DIRECTORY]".into()),
    }
    Ok(())
}

fn checkpoint() -> Result<(), Box<dyn Error>> {
    let root = path("ATA_INC_FIXTURE_ROOT")?;
    let tool = path("ATA_INC_FIXTURE_TOOL")?;
    let ata = path("ATA_INC_FIXTURE_ATA")?;
    let src = root.join("src");
    fs::create_dir(&src)?;
    fs::write(src.join("subject.py"), INC_PROGRAM)?;
    for args in [
        &[
            "init",
            "--original",
            "inc-fixture:original",
            "--target",
            "inc-fixture:target",
            "--workspace",
            "migrated",
        ][..],
        &["discover"],
        &["record", "inc"],
        &["files", "inc"],
    ] {
        let status = Command::new(&ata)
            .arg("--project")
            .arg(&root)
            .args(args)
            .env("ATA_TOOL_PATH", &tool)
            .status()?;
        if !status.success() {
            return Err(format!("ata {} failed ({status})", args[0]).into());
        }
    }
    Ok(())
}

fn path(name: &str) -> io::Result<PathBuf> {
    env::var_os(name)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| io::Error::other(format!("{name} must be an absolute path")))
}
