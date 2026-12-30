//! The case-file runner: `harness-compare --cases <file> --site <binary>
//! --ansible <checkout> [<name>...]` runs the comparisons that a site's case
//! file names, each as a case of the crate's runner, and `harness-compare
//! --cases <file> --list` prints their names. What it reads, what it refuses
//! and what it prints are [`telepatch_harness::cases`]'s.

use std::process::ExitCode;

fn main() -> ExitCode {
    telepatch_harness::cases::main()
}
