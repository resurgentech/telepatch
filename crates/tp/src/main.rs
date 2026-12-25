use std::ffi::OsString;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use tp::check_understanding;
use tp::classify::{Options, classify_playbook};
use tp::{capture, compare, import, matching, site};

/// telepatch tooling: run and build the site you are in; understand and
/// port Ansible roles.
#[derive(Parser)]
#[command(name = "tp", version, about)]
struct Cli {
    /// Change to this directory before anything else.
    #[arg(short = 'C', value_name = "DIR")]
    dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Command>,
}

/// The commands that go to the site the directory is in. `tp` builds the
/// site's binary with cargo, a debug build, and becomes it. Everything after
/// the command's name is the site's, unread and in order: clap is not shown
/// it (see [`site_arguments`]), so these have no arguments here.
#[derive(Subcommand, Clone, Copy)]
enum SiteCommand {
    /// Build the site you are in and start its `plan`. Everything after
    /// `plan` goes to the site as typed, `--help` included.
    #[command(
        disable_help_flag = true,
        override_usage = "tp [-C <DIR>] plan [ARGS]..."
    )]
    Plan,
    /// Build the site you are in and start its `run`. Everything after
    /// `run` goes to the site as typed, `--help` included.
    #[command(
        disable_help_flag = true,
        override_usage = "tp [-C <DIR>] run [ARGS]..."
    )]
    Run,
    /// Build the site you are in and start its `list`. Everything after
    /// `list` goes to the site as typed, `--help` included.
    #[command(
        disable_help_flag = true,
        override_usage = "tp [-C <DIR>] list [ARGS]..."
    )]
    List,
    /// Build the site you are in and start its `cache`. Everything after
    /// `cache` goes to the site as typed, `--help` included.
    #[command(
        disable_help_flag = true,
        override_usage = "tp [-C <DIR>] cache [ARGS]..."
    )]
    Cache,
}

impl SiteCommand {
    const ALL: [SiteCommand; 4] = [
        SiteCommand::Plan,
        SiteCommand::Run,
        SiteCommand::List,
        SiteCommand::Cache,
    ];

    /// The command's name: the word typed, and the site's own command.
    fn name(self) -> &'static str {
        match self {
            SiteCommand::Plan => "plan",
            SiteCommand::Run => "run",
            SiteCommand::List => "list",
            SiteCommand::Cache => "cache",
        }
    }
}

#[derive(Subcommand)]
enum Command {
    #[command(flatten)]
    Site(SiteCommand),
    /// Build the site you are in as a static binary, the one that is copied
    /// to a machine or into an image, and print its path: a release build
    /// by cargo for a Linux musl target. stdout is the path on one line and
    /// nothing else; cargo's progress and errors are on stderr. A file that
    /// is not static, or a build that fails, exits 1; no site to build
    /// exits 2. It copies nothing.
    Build {
        /// The target triple cargo builds for. Default: the Linux musl
        /// target of the processor `tp` runs on.
        #[arg(long, value_name = "TRIPLE")]
        target: Option<String>,
        /// Print the report as one JSON object on one line instead: the
        /// path, the target, the size in bytes.
        #[arg(long)]
        json: bool,
    },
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

/// Where the arguments of a site command start in the command line: the
/// place after the command's name, when the first word after `tp` and its
/// `-C` is one of the four. Everything from there on is the site's, and no
/// parser reads it: one would take the first bare `--` for itself and answer
/// `--help`.
fn site_arguments(args: &[OsString]) -> Option<usize> {
    let mut at = 1;
    loop {
        let arg = args.get(at)?;
        if arg == "-C" {
            // The directory is the next word.
            at += 2;
        } else if arg.as_encoded_bytes().starts_with(b"-C") {
            // The directory is joined to the flag.
            at += 1;
        } else {
            let site = SiteCommand::ALL.iter().any(|c| arg == c.name());
            return site.then_some(at + 1);
        }
    }
}

/// The `error` object of the run log, which the engine prints for a usage
/// error of `run --json` and `plan --json`: the same three keys in the same
/// order. `tp` does not link the engine, so the shape is written here, and a
/// test reads the line back as the engine's event.
#[derive(serde::Serialize)]
struct ErrorEvent<'a> {
    ev: &'static str,
    exit: u8,
    message: &'a str,
}

/// A failure of `tp`'s own in a command that finds a site. In the JSON
/// face it is one `error` object on stdout and nothing on stderr; in the
/// text face, `tp <command>: <message>` on stderr and nothing on stdout.
fn failure(command: &str, json: bool, exit: u8, message: &str) -> ExitCode {
    if json {
        let event = ErrorEvent {
            ev: "error",
            exit,
            message,
        };
        println!(
            "{}",
            serde_json::to_string(&event).expect("an event always serializes")
        );
    } else {
        eprintln!("tp {command}: {message}");
    }
    ExitCode::from(exit)
}

/// A failure of `tp`'s own in a site command: the site was not started.
/// The face is the JSON one with `--json` among the site's arguments.
fn site_failure(command: SiteCommand, args: &[OsString], exit: u8, message: &str) -> ExitCode {
    let json = args.iter().any(|a| a == "--json");
    failure(command.name(), json, exit, message)
}

/// Builds the site the current directory is in and becomes its binary, in
/// the current directory, with the command's name and `args` as typed. It
/// returns only when the site was not started.
fn start_site(command: SiteCommand, args: &[OsString]) -> ExitCode {
    let built = site::build(&site::BuildRequest {
        dir: PathBuf::from("."),
        static_build: None,
    });
    let report = match built {
        Ok(report) => report,
        Err(e) => return site_failure(command, args, e.exit_code(), &e.message()),
    };
    let e = std::process::Command::new(&report.path)
        .arg(command.name())
        .args(args)
        .exec();
    let message = format!("{} could not be started: {e}", report.path.display());
    site_failure(command, args, 1, &message)
}

/// Builds the site the current directory is in as a static binary and
/// prints where cargo left it: the path on one line, or with `json` the
/// report as one object on one line. Nothing else goes to stdout, and
/// nothing of `tp`'s to stderr when the build works.
fn build_site(target: Option<String>, json: bool) -> ExitCode {
    let built = site::build(&site::BuildRequest {
        dir: PathBuf::from("."),
        static_build: Some(site::StaticBuild { target }),
    });
    let report = match built {
        Ok(report) => report,
        Err(e) => return failure("build", json, e.exit_code(), &e.message()),
    };
    let mut line = if json {
        match serde_json::to_vec(&report) {
            Ok(line) => line,
            // A path that is not UTF-8 is no JSON string.
            Err(e) => {
                let message = format!("the report is not JSON: {e}");
                return failure("build", json, 1, &message);
            }
        }
    } else {
        // The path as the system has it, byte for byte.
        report.path.as_os_str().as_bytes().to_vec()
    };
    line.push(b'\n');
    match std::io::stdout().write_all(&line) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("tp build: the path could not be written to stdout: {e}");
            ExitCode::from(1)
        }
    }
}

fn main() -> ExitCode {
    // clap reads the command line up to the name of a site command, and no
    // further: what follows is the site's.
    let args: Vec<OsString> = std::env::args_os().collect();
    let (ours, the_sites) = args.split_at(site_arguments(&args).unwrap_or(args.len()));
    let cli = Cli::parse_from(ours);
    if let Some(dir) = &cli.dir
        && let Err(e) = std::env::set_current_dir(dir)
    {
        let message = format!("-C {}: {e}", dir.display());
        return match cli.command {
            Some(Command::Site(command)) => site_failure(command, the_sites, 2, &message),
            Some(Command::Build { json, .. }) => failure("build", json, 2, &message),
            _ => {
                eprintln!("tp: {message}");
                ExitCode::from(2)
            }
        };
    }
    match cli.command {
        None => ExitCode::SUCCESS,
        Some(Command::Site(command)) => start_site(command, the_sites),
        Some(Command::Build { target, json }) => build_site(target, json),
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
