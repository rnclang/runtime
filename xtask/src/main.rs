//! Tasks of the repository that need more than `cargo`.
//!
//! Run them with `cargo xtask <task>`. The tasks that build packs arrive with
//! the issue that defines packs.

use std::process::ExitCode;

const USAGE: &str = "usage: cargo xtask <task>

Tasks:
  help    Print this text
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None | Some("help" | "--help" | "-h") => {
            print!("{USAGE}");
            ExitCode::SUCCESS
        }
        Some(task) => {
            eprintln!("xtask: unknown task {task:?}\n\n{USAGE}");
            ExitCode::from(2)
        }
    }
}
