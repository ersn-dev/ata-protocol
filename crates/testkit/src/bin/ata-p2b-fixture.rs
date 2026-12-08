//! Prepare a small checkpoint for the H10 receipt experiment, without copying ATA state.

use std::{env, error::Error, fs, io, path::PathBuf, process::Command};

use ata_testkit::{INC_PROGRAM, install_test_tool};

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    match args.as_slice() {
        [flag, plugin] if flag == "--install-plugin" => {
            fs::create_dir(plugin)?;
            install_test_tool(plugin.into(), &[-1, 1], &["result"]);
        }
        [] => checkpoint()?,
        _ => return Err("usage: ata-p2b-fixture [--install-plugin DIRECTORY]".into()),
    }
    Ok(())
}

fn checkpoint() -> Result<(), Box<dyn Error>> {
    let root = path("ATA_P2B_ROOT")?;
    let plugin = path("ATA_P2B_PLUGIN")?;
    let ata = path("ATA_P2B_ATA")?;
    let src = root.join("src");
    fs::create_dir(&src)?;
    fs::write(src.join("subject.py"), INC_PROGRAM)?;
    for args in [
        &[
            "init",
            "--source",
            "inc-fixture:original",
            "--target",
            "inc-fixture:port",
            "--out",
            "port",
        ][..],
        &["discover"],
        &["record", "inc"],
        &["scaffold", "inc"],
    ] {
        let status = Command::new(&ata)
            .arg("--repo")
            .arg(&root)
            .args(args)
            .env("ATA_PLUGIN_PATH", &plugin)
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
