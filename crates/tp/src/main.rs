use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use tp::check_understanding;
use tp::classify::{Options, classify_playbook};
use tp::{capture, compare, import, matching};

/// telepatch tooling: understand and port Ansible roles.
#[derive(Parser)]
#[command(name = "tp", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Classify a playbook's tasks into the design's patterns and print the
    /// "Current method" section.
    Classify {
        /// Playbook to classify.
        playbook: PathBuf,
        /// Directory holding the roles. Default: the nearest `roles/`
        /// directory found by searching upward from the playbook.
        #[arg(long)]
        roles_path: Option<PathBuf>,
        /// Output paths are relative to this. Default: the parent of the
        /// roles directory.
        #[arg(long)]
        base: Option<PathBuf>,
        /// Print JSON instead of Markdown.
        #[arg(long)]
        json: bool,
        /// Print the `## Task intent` skeleton instead: one row per task
        /// with Task, Method and Signals filled and the judgment columns
        /// (Intent, Shape, Adequate, Primitive) left empty.
        #[arg(long, conflicts_with = "json")]
        intent_skeleton: bool,
        /// Leave this role's tasks out of the skeleton (another doc covers
        /// it). Repeatable.
        #[arg(long = "skip-role", value_name = "ROLE")]
        skip_roles: Vec<String>,
    },
    /// Emit telepatch Rust from an Ansible role, a directory of roles or a
    /// playbook: one module per role, `// TODO(port)` where the mapping is
    /// not mechanical.
    Import {
        /// Role directory, directory of roles, or playbook.
        input: PathBuf,
        /// Directory holding the roles (default: derived from the input).
        #[arg(long)]
        roles_path: Option<PathBuf>,
        /// Write the files (`lib.rs`, `flags.rs`, `<role>.rs`) into this
        /// directory instead of printing them.
        #[arg(long)]
        out: Option<PathBuf>,
        /// Print the per-role report (Markdown). Without `--out` the code is
        /// then not printed.
        #[arg(long)]
        report: bool,
    },
    /// Check an understanding doc: required levels in order, dated sources,
    /// no hedge words, a `Decision:` line. Prints one line per problem and
    /// exits 1, or prints `ok`.
    CheckUnderstanding {
        /// Understanding doc (Markdown).
        doc: PathBuf,
        /// Also require the trial-only `## skill-feedback` section.
        #[arg(long)]
        require_feedback: bool,
        /// Also check that the Task intent table has one row per in-scope
        /// task of this playbook (the mirrored copy under conversion/).
        #[arg(long)]
        playbook: Option<PathBuf>,
        /// Roles directory for `--playbook` (default: found from the playbook).
        #[arg(long, requires = "playbook")]
        roles_path: Option<PathBuf>,
        /// With `--playbook`: roles whose tasks the doc does not row
        /// (another doc covers them). Repeatable; must match the skeleton's.
        #[arg(long = "skip-role", value_name = "ROLE", requires = "playbook")]
        skip_roles: Vec<String>,
    },
    /// Capture what a machine holds, over the person's own ssh: the script
    /// `tp` carries runs on the machine as root (`sudo -n sh -s`), once for
    /// the state and once for the versions. Writes `<out>/<side>.state` and
    /// `<out>/<side>.versions` only when both worked; a failed capture exits
    /// 1, a bad argument exits 2.
    Capture {
        /// The ssh destination (`[user@]host` or an alias of the ssh config).
        #[arg(long, value_name = "DEST")]
        host: String,
        /// An ssh option, `Key=Value`, handed to ssh as `-o`. Repeatable, in
        /// order; `tp` adds none of its own.
        #[arg(long = "ssh-option", value_name = "K=V")]
        ssh_options: Vec<String>,
        /// Users whose account sections the state capture adds.
        #[arg(long, value_name = "A,B", value_delimiter = ',')]
        users: Vec<String>,
        /// Which machine of the proof this is; it names the files.
        #[arg(long, value_parser = ["ansible", "telepatch"])]
        side: String,
        /// The capture directory (made when missing).
        #[arg(long, value_name = "DIR")]
        out: PathBuf,
    },
    /// Say whether two captures are the same: `same` or
    /// `same_except_declared` exit 0, `not_same` or
    /// `differences_do_not_fit` exit 1, a bad input exits 2. Writes no file.
    Compare {
        /// Directory holding ansible.state and telepatch.state, and
        /// optionally ansible.versions and telepatch.versions.
        dir: PathBuf,
        /// The written-down differences: a JSON array of entries, each with
        /// `why`, optional `distros`, and `adds` and `lacks` lists of
        /// `{section, line}`.
        #[arg(long, value_name = "FILE.json")]
        differences: Option<PathBuf>,
        /// Distro id of the captured machines; an entry scoped to distros
        /// applies only when this is one of them.
        #[arg(long, value_name = "ID")]
        distro: Option<String>,
        /// Print the report as one JSON object.
        #[arg(long)]
        json: bool,
    },
    /// Answer whether a port matches its Ansible original, from two captures:
    /// `Same.`, or the same except what is written down, exit 0; not the
    /// same, or a written-down difference that did not happen, exit 1, each
    /// line behind it named; a bad input exits 2. It builds no machine, runs
    /// neither side and writes no file.
    Match {
        /// The directory `tp capture` fills: ansible.state and
        /// telepatch.state, and optionally ansible.versions and
        /// telepatch.versions.
        dir: PathBuf,
        /// The written-down differences: a JSON array of entries, each with
        /// `why`, optional `distros`, and `adds` and `lacks` lists of
        /// `{section, line}`.
        #[arg(long, value_name = "FILE.json")]
        differences: Option<PathBuf>,
        /// Distro id of the captured machines; an entry scoped to distros
        /// applies only when this is one of them.
        #[arg(long, value_name = "ID")]
        distro: Option<String>,
        /// Print the report as one JSON object on one line.
        #[arg(long)]
        json: bool,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        None => ExitCode::SUCCESS,
        Some(Command::Capture {
            host,
            ssh_options,
            users,
            side,
            out,
        }) => {
            let side = side.parse().expect("clap admits only the two sides");
            match capture::capture(&capture::CaptureRequest {
                host,
                ssh_options,
                users,
                side,
                out,
            }) {
                Ok(report) => {
                    print!("{}", report.to_text());
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("tp capture: {e}");
                    ExitCode::from(e.exit_code())
                }
            }
        }
        Some(Command::Compare {
            dir,
            differences,
            distro,
            json,
        }) => match compare::compare(&compare::CompareRequest {
            dir,
            differences,
            distro,
        }) {
            Ok(report) => {
                if json {
                    println!("{}", report.to_json());
                } else {
                    print!("{}", report.to_text());
                }
                ExitCode::from(report.exit_code())
            }
            Err(e) => {
                eprintln!("tp compare: {e}");
                ExitCode::from(2)
            }
        },
        Some(Command::Match {
            dir,
            differences,
            distro,
            json,
        }) => match matching::answer(&matching::MatchRequest {
            dir,
            differences,
            distro,
        }) {
            Ok(report) => {
                if json {
                    println!("{}", report.to_json());
                } else {
                    print!("{}", report.to_text());
                }
                ExitCode::from(report.exit_code())
            }
            Err(e) => {
                eprintln!("tp match: {e}");
                ExitCode::from(e.exit_code())
            }
        },
        Some(Command::CheckUnderstanding {
            doc,
            require_feedback,
            playbook,
            roles_path,
            skip_roles,
        }) => match check_understanding::check_file(
            &doc,
            check_understanding::Options { require_feedback },
        )
        .and_then(|mut problems| {
            if let Some(pb) = playbook {
                let report = classify_playbook(&Options {
                    playbook: pb,
                    roles_path,
                    base: None,
                    skip_roles,
                })
                .map_err(|e| e.to_string())?;
                let text = std::fs::read_to_string(&doc).map_err(|e| e.to_string())?;
                let rows = check_understanding::intent_row_count(&text);
                let want = report.intent_rows.len();
                if rows != want {
                    problems.push(format!(
                        "{}: Task intent has {rows} rows; the playbook has {want} in-scope tasks",
                        doc.display()
                    ));
                }
            }
            Ok(problems)
        }) {
            Ok(problems) if problems.is_empty() => {
                println!("ok");
                ExitCode::SUCCESS
            }
            Ok(problems) => {
                for p in problems {
                    println!("{p}");
                }
                ExitCode::FAILURE
            }
            Err(e) => {
                eprintln!("tp check-understanding: {e}");
                ExitCode::FAILURE
            }
        },
        Some(Command::Import {
            input,
            roles_path,
            out,
            report,
        }) => match import::import(&import::Options {
            input,
            roles_path,
            base: None,
        }) {
            Ok(o) => {
                if let Some(dir) = &out {
                    if let Err(e) = std::fs::create_dir_all(dir).and_then(|()| {
                        o.files
                            .iter()
                            .try_for_each(|(n, t)| std::fs::write(dir.join(n), t))
                    }) {
                        eprintln!("tp import: {}: {e}", dir.display());
                        return ExitCode::FAILURE;
                    }
                } else if !report {
                    for (n, t) in &o.files {
                        println!("// ===== {n} =====\n{t}");
                    }
                }
                if report {
                    print!("{}", o.report());
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("tp import: {e}");
                ExitCode::FAILURE
            }
        },
        Some(Command::Classify {
            playbook,
            roles_path,
            base,
            json,
            intent_skeleton,
            skip_roles,
        }) => {
            // The provenance line shows the command as typed, so the doc's
            // regeneration command is right whatever the working directory.
            let invocation = std::env::args()
                .enumerate()
                .map(|(i, a)| if i == 0 { "tp".to_string() } else { a })
                .collect::<Vec<_>>()
                .join(" ");
            match classify_playbook(&Options {
                playbook,
                roles_path,
                base,
                skip_roles,
            }) {
                Ok(report) => {
                    if json {
                        println!("{}", report.to_json());
                    } else if intent_skeleton {
                        print!("{}", report.to_intent_skeleton(&invocation));
                    } else {
                        print!("{}", report.to_markdown());
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("tp classify: {e}");
                    ExitCode::FAILURE
                }
            }
        }
    }
}
