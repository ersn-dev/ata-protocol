use std::{env, process::ExitCode};

const LIMIT: i64 = 1_000_000_000;
const MAX_ARGS: usize = 1000;

fn is_ascii_int(s: &str) -> bool {
    let digits = s.strip_prefix(['+', '-']).unwrap_or(s);
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() || args.len() > MAX_ARGS {
        eprintln!("usage: stats <int>...");
        return ExitCode::FAILURE;
    }
    let mut sum: i64 = 0;
    let mut min = i64::MAX;
    let mut max = i64::MIN;
    for raw in &args {
        let s = raw.trim_matches([' ', '\t']);
        if !is_ascii_int(s) {
            eprintln!("invalid integer: {raw}");
            return ExitCode::FAILURE;
        }
        let Ok(n) = s.parse::<i64>() else {
            eprintln!("out of range: {raw}");
            return ExitCode::FAILURE;
        };
        if !(-LIMIT..=LIMIT).contains(&n) {
            eprintln!("out of range: {raw}");
            return ExitCode::FAILURE;
        }
        sum += n;
        min = min.min(n);
        max = max.max(n);
    }
    println!("count={} sum={} min={} max={}", args.len(), sum, min, max);
    ExitCode::SUCCESS
}
