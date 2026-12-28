use std::{collections::HashMap, env, fs, process::ExitCode};

const LIMIT: i64 = 1_000_000_000;

fn is_ascii_int(s: &str) -> bool {
    let digits = s.strip_prefix(['+', '-']).unwrap_or(s);
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

fn load_rates(path: &str) -> HashMap<String, i64> {
    let text = fs::read_to_string(path).expect("read rates");
    let mut rates = HashMap::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        if let (Some(code), Some(rate), None) = (parts.next(), parts.next(), parts.next()) {
            if let Ok(value) = rate.parse::<i64>() {
                rates.insert(code.to_owned(), value);
            }
        }
    }
    rates
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.len() != 2 {
        eprintln!("usage: convert <currency> <amount>");
        return ExitCode::FAILURE;
    }
    let rates = load_rates("data/rates.txt");
    let code = if args[0].is_ascii() {
        args[0].to_ascii_uppercase()
    } else {
        String::new()
    };
    let Some(&rate) = rates.get(&code) else {
        eprintln!("unknown currency: {}", args[0]);
        return ExitCode::FAILURE;
    };
    let raw = args[1].trim_matches([' ', '\t']);
    if !is_ascii_int(raw) {
        eprintln!("invalid amount: {}", args[1]);
        return ExitCode::FAILURE;
    }
    let Ok(amount) = raw.parse::<i64>() else {
        eprintln!("out of range: {}", args[1]);
        return ExitCode::FAILURE;
    };
    if !(-LIMIT..=LIMIT).contains(&amount) {
        eprintln!("out of range: {}", args[1]);
        return ExitCode::FAILURE;
    }
    let total = amount * rate;
    fs::write("receipt.txt", format!("{code}:{total}\n")).expect("write receipt");
    println!("{total}");
    ExitCode::SUCCESS
}
