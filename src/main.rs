#![forbid(unsafe_code)]

use std::process::ExitCode;

fn main() -> ExitCode {
    volumeback::cli::main()
}
