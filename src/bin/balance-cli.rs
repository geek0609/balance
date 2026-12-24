//! Command line access to Balance, for scripts, agents and terminals.
use std::io::Write;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = balance::cli::run(&args);
    // A closed pipe, as with "| head", is not worth a panic.
    let _ = std::io::stdout().write_all(&result.stdout);
    let _ = std::io::stderr().write_all(result.stderr.as_bytes());
    std::process::exit(result.code);
}
