//! The runner: what a test binary's `main` calls.
//!
//! [`main`] reads the process's arguments, working directory and
//! environment and hands them to [`run_with`], which does the work. The
//! arguments are an optional name, matched as a substring of each case's
//! name, and `--list`. The cases run in the order given, one at a time,
//! and each prints `PASS <name>` or `FAIL <name>: <why>`; there is no third
//! result. A case gets a [`Context`], asks it for a machine, and may hand
//! the machine back; it may ask for Docker and start containers on it,
//! plain ones or ones that publish ports and take variables and a command
//! (`docker`). A machine or a container that is still up when the case ends is
//! taken down. The Docker daemon is the run's: every case that asks gets the
//! same one, and it is taken down when the run ends.
//!
//! A run's label is the UTC time it started (`20261223t150946z`). A case's
//! machine is named `<case>-<label>` with each `_` as `-`, and its files go
//! under `target/harness/<label>/<case>/` in the directory the runner was
//! started in. The run's Docker daemon is named `<label>-docker`, and its
//! files go under `target/harness/<label>/_docker/`.

use std::any::Any;
use std::io::{self, Write};
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::cleanup::{self, Cleanup, DownError};
use crate::docker::{Container, ContainerRequest, Containers, Docker, DockerError, DockerRun};
use crate::provider::{
    DOCKER_PROVIDER_ENV, MACHINE_PROVIDER_ENV, Machine, MachineProvider, ProviderError, Providers,
};

/// Why a case failed: any error, so a case can write `?` on the harness's
/// errors and its own, or fail with its own sentence,
/// `Err("run 2 changed something".into())`.
pub type CaseError = Box<dyn std::error::Error + Send + Sync>;

/// What a case returns.
pub type CaseResult = Result<(), CaseError>;

/// A named test: a function that takes a [`Context`] and passes or fails.
pub struct Case {
    name: String,
    run: Box<dyn Fn(&mut Context<'_>) -> CaseResult>,
}

impl Case {
    /// A name is lowercase letters, digits, `_` and `-`, starting with a
    /// letter or a digit, so that it makes a machine name; the runner refuses
    /// any other before anything runs.
    pub fn new(
        name: impl Into<String>,
        run: impl Fn(&mut Context<'_>) -> CaseResult + 'static,
    ) -> Case {
        Case {
            name: name.into(),
            run: Box::new(run),
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }
}

/// What the cases of one run share.
struct RunState {
    /// Whether the machine provider's `check` passed in this run.
    checked: bool,
    /// The run's Docker, brought up at the first ask.
    docker: DockerRun,
}

/// What a running case gets from the runner.
pub struct Context<'r> {
    name: &'r str,
    label: &'r str,
    dir: PathBuf,
    providers: &'r Providers,
    cleanup: &'r Cleanup,
    /// What the run's cases share.
    run: &'r mut RunState,
    /// The containers the case started, and the host ports they hold.
    containers: Containers,
    /// The first hand-back whose `down` failed: it fails the case.
    release_failed: Option<String>,
    /// The run's output, where the case's own lines go.
    out: &'r mut dyn Write,
}

impl Context<'_> {
    /// The case's name.
    pub fn name(&self) -> &str {
        self.name
    }

    /// The run's label.
    pub fn run_label(&self) -> &str {
        self.label
    }

    /// The case's directory, `target/harness/<label>/<case>/` under the directory
    /// the runner was started in, made before the case runs.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The two providers' paths, to put on a process the case starts
    /// ([`Providers::set_env`]).
    pub fn providers(&self) -> &Providers {
        self.providers
    }

    /// Brings up the case's machine, `<case>-<label>`, with `memory_gib` of
    /// memory and `disk_gib` of disk (the provider's choice when none). The
    /// provider's `check` runs first, unless it already passed in this run.
    /// The machine provider's `--out` and `provider.log` are the case's
    /// directory. The machine is taken down when the case ends; a case has one
    /// machine up at a time, and can bring up another after
    /// [`Context::release`].
    pub fn machine(
        &mut self,
        memory_gib: u32,
        disk_gib: Option<u32>,
    ) -> Result<Machine, ProviderError> {
        let name = self.machine_name();
        MachineProvider::check_request(&name, memory_gib, disk_gib)?;
        let provider = self.providers.machine();
        if !self.run.checked {
            provider.check(&self.dir)?;
            self.run.checked = true;
        }
        self.cleanup
            .machine_up(&provider, &name, memory_gib, disk_gib, &self.dir)
    }

    /// Takes the case's machine down now. A failed `down` fails the case, even
    /// if the case goes on, and is tried once more when the case ends.
    pub fn release(&mut self, machine: Machine) -> Result<(), DownError> {
        drop(machine);
        let r = self.cleanup.release(&self.machine_name());
        if let Err(e) = &r {
            self.release_failed.get_or_insert_with(|| e.to_string());
        }
        r
    }

    /// The name of the case's machine, `<case>-<label>` with each `_` as `-`:
    /// every machine of the case has it.
    pub fn machine_name(&self) -> String {
        format!("{}-{}", self.name.replace('_', "-"), self.label)
    }

    /// The run's Docker, from the Docker provider and from nowhere else. All
    /// cases of a run share one daemon. At the run's first ask the provider
    /// gets `check`, then `up --name <label>-docker --out
    /// <start>/target/harness/<label>/_docker`, and the `provider.log` of its
    /// calls is in that directory. Every later ask, in this case or a later
    /// one, gets the same Docker, and the provider is not called. `down` comes
    /// when the run ends, not when the case does. With nothing at the
    /// provider's path the case fails with `no docker provider at <path>` and
    /// no `docker` command is run. A `check` or `up` that fails fails the case
    /// that asked; each later case that asks fails with the same reason, and
    /// the provider is not called again.
    pub fn docker(&mut self) -> Result<Docker, DockerError> {
        self.run.docker.ask(self.providers)
    }

    /// Starts a plain container on the run's Docker ([`Context::docker`]):
    /// `docker run -d --rm --name <name> <image> sleep infinity`. It is
    /// [`Context::container_with`] for a request that has an image and
    /// nothing else.
    pub fn container(&mut self, image: &str) -> Result<Container, DockerError> {
        self.container_with(&ContainerRequest::new(image))
    }

    /// Starts the container `request` asks for on the run's Docker
    /// ([`Context::docker`]): `docker run -d --rm --name <name> [-p
    /// <publish_addr>:<P>:<port>]... [-e <NAME>=<value>]... <image>
    /// <command>`, with `sleep infinity` as the command when the request has
    /// none. The name is `<case>-<label>-<pid>-<n>` for the nth name the case
    /// gave to `docker run`.
    ///
    /// For each port the request publishes the harness picks `<P>`, the
    /// lowest port of the endpoint's range that no container of this case is
    /// on. When Docker says it is taken (`port is already allocated`,
    /// `address already in use`) the harness removes what the failed start
    /// left and tries the next port. Any other failure is the case's at once,
    /// with the end of stderr; with every port taken the error names the
    /// range. The host port and where to dial are read back with
    /// [`Container::host_port`] and [`Container::dial`]. Two containers of a
    /// case that are up at once get different ports, and a port is free again
    /// for the next case.
    ///
    /// A port of 0, a port given twice, a variable whose name is empty or
    /// holds `=`, an image that is not one plain argument, and more ports
    /// than the range holds are refused before `docker` runs.
    ///
    /// The container is removed with `docker rm -f <name>` when the case
    /// ends, passed, failed or panicked; a failed removal fails the case. The
    /// daemon stays up for the next case.
    pub fn container_with(&mut self, request: &ContainerRequest) -> Result<Container, DockerError> {
        // before the provider is asked: a request refused whatever the
        // endpoint is brings no daemon up
        request.check()?;
        let d = self.docker()?;
        let name = format!(
            "{}-{}-{}",
            self.machine_name(),
            std::process::id(),
            self.containers.given() + 1
        );
        self.containers.start(&d, &name, request)
    }

    /// Removes the case's containers, the last started first. Why each
    /// removal that failed did.
    fn remove_containers(&mut self) -> Vec<String> {
        let Some(d) = self.run.docker.docker() else {
            return Vec::new();
        };
        self.containers.remove_all(d)
    }

    /// Prints one line of the case's own to the run's output, between the
    /// case's `start` line and its result.
    pub fn say(&mut self, line: &str) {
        say(&mut *self.out, line);
    }
}

/// Runs a test binary: [`run_with`] with this process's arguments, its
/// working directory, `TP_MACHINE_PROVIDER` and `TP_DOCKER_PROVIDER`, a label
/// from the clock, and stdout.
pub fn main(cases: &[Case]) -> ExitCode {
    let args: Vec<String> = std::env::args_os()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let start = match std::env::current_dir() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("cannot read the working directory: {e}");
            return ExitCode::from(2);
        }
    };
    let providers = Providers::resolve(
        &start,
        std::env::var_os(MACHINE_PROVIDER_ENV).as_deref(),
        std::env::var_os(DOCKER_PROVIDER_ENV).as_deref(),
    );
    let label = run_label(SystemTime::now());
    ExitCode::from(run_with(
        cases,
        &args,
        &start,
        &providers,
        &label,
        &mut io::stdout(),
    ))
}

/// Parses `args` (the program's name first), then lists or runs the cases
/// that match, printing to `out`, and returns the exit code: 0 when at least
/// one case ran and every one passed, or for `--list`; 1 when a case failed,
/// none matched, or the run's Docker daemon was not taken down; 2 for a usage
/// error or a case name the runner refuses. Files go under
/// `<start>/target/harness/<label>/`. The run's Docker daemon, if a case asked
/// for it, is taken down after the last case and before the last line.
pub fn run_with(
    cases: &[Case],
    args: &[String],
    start: &Path,
    providers: &Providers,
    label: &str,
    out: &mut dyn Write,
) -> u8 {
    let prog = args.first().map_or("the test binary", String::as_str);
    let (list, wanted) = match parse_args(args.get(1..).unwrap_or_default()) {
        Ok(a) => a,
        Err(why) => {
            say(out, &format!("{why}\nusage: {prog} [--list] [<name>]"));
            return 2;
        }
    };
    if let Err(why) = check_cases(cases) {
        say(out, &why);
        return 2;
    }
    if !name_ok(label, false) {
        say(
            out,
            &format!(
                "run label {label:?}: lowercase letters, digits and - only, not starting with -"
            ),
        );
        return 2;
    }
    let picked: Vec<&Case> = cases
        .iter()
        .filter(|c| wanted.is_none_or(|w| c.name.contains(w)))
        .collect();
    if let Some(w) = wanted
        && picked.is_empty()
    {
        say(out, &format!("no case matches {w:?}"));
        return 1;
    }
    if list {
        for c in &picked {
            say(out, &c.name);
        }
        return 0;
    }
    if picked.is_empty() {
        say(out, "no case to run");
        return 1;
    }
    let base = start.join("target/harness").join(label);
    say(
        out,
        &format!(
            "run {label}: {} case{}, files under {}",
            picked.len(),
            if picked.len() == 1 { "" } else { "s" },
            base.display()
        ),
    );
    // the record of the cases' machines, then the run's Docker with a record
    // of its own: a signal takes them down in that order
    let cleanup = Cleanup::new();
    let mut state = RunState {
        checked: false,
        docker: DockerRun::new(label, &base),
    };
    let mut failed = 0;
    for case in &picked {
        // no case starts once a signal has come
        if cleanup::stopping().is_some() {
            cleanup::wait_for_exit();
        }
        say(out, &format!("start {}", case.name));
        let why = run_case(case, &base, label, providers, &cleanup, &mut state, out);
        // a case whose child was stopped by the signal says nothing: the
        // signal's cleanup ends the process
        if cleanup::stopping().is_some() {
            cleanup::wait_for_exit();
        }
        if why.is_empty() {
            say(out, &format!("PASS {}", case.name));
        } else {
            failed += 1;
            say(out, &format!("FAIL {}: {}", case.name, why.join("\n  ")));
        }
    }
    // the last case is over and its containers are removed: the run's Docker
    // goes down. Its down is no case's, so a failed one fails the run.
    let mut code = u8::from(failed > 0);
    if let Err(downs) = state.docker.finish() {
        for e in &downs.0 {
            say(out, &e.to_string());
        }
        code = 1;
    }
    say(
        out,
        &format!("{} passed, {failed} failed", picked.len() - failed),
    );
    code
}

/// Runs one case, then removes its containers and takes down the machine it
/// left up. The run's Docker stays up. Every reason the case failed, none
/// when it passed.
fn run_case(
    case: &Case,
    base: &Path,
    label: &str,
    providers: &Providers,
    cleanup: &Cleanup,
    run: &mut RunState,
    out: &mut dyn Write,
) -> Vec<String> {
    let dir = base.join(&case.name);
    if let Err(e) = std::fs::create_dir_all(&dir) {
        return vec![format!("cannot make its directory {}: {e}", dir.display())];
    }
    let mut cx = Context {
        name: &case.name,
        label,
        dir,
        providers,
        cleanup,
        run,
        containers: Containers::default(),
        release_failed: None,
        out,
    };
    let r = panic::catch_unwind(AssertUnwindSafe(|| (case.run)(&mut cx)));
    let mut why = Vec::new();
    match r {
        Ok(Ok(())) => why.extend(cx.release_failed.take()),
        Ok(Err(e)) => why.push(e.to_string()),
        Err(p) => why.push(format!("panicked: {}", panic_message(p.as_ref()))),
    }
    why.extend(cx.remove_containers());
    if let Err(downs) = cleanup.finish() {
        why.extend(downs.0.iter().map(ToString::to_string));
    }
    why
}

fn panic_message(p: &(dyn Any + Send)) -> String {
    if let Some(s) = p.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = p.downcast_ref::<String>() {
        s.clone()
    } else {
        "a value that is not a message".to_string()
    }
}

/// `--list` and the name, from the arguments after the program's name.
fn parse_args(args: &[String]) -> Result<(bool, Option<&str>), String> {
    let mut list = false;
    let mut name = None;
    for a in args {
        if a == "--list" {
            if list {
                return Err("--list is given twice".to_string());
            }
            list = true;
        } else if a.starts_with('-') {
            return Err(format!("unknown argument {a:?}"));
        } else if a.is_empty() {
            return Err("the name is empty".to_string());
        } else if let Some(first) = name {
            return Err(format!("one name only: {first:?}, then {a:?}"));
        } else {
            name = Some(a.as_str());
        }
    }
    Ok((list, name))
}

/// Refuses a case name that cannot make a machine name or a directory, and
/// a name given twice.
fn check_cases(cases: &[Case]) -> Result<(), String> {
    for (i, c) in cases.iter().enumerate() {
        if !name_ok(&c.name, true) {
            return Err(format!(
                "case {:?}: a case name is lowercase letters, digits, _ and -, starting with a letter or a digit",
                c.name
            ));
        }
        if cases[..i].iter().any(|o| o.name == c.name) {
            return Err(format!("case {:?} is given twice", c.name));
        }
    }
    Ok(())
}

/// `[a-z0-9][a-z0-9-]*`, with `_` too when `underscore`.
pub(crate) fn name_ok(name: &str, underscore: bool) -> bool {
    let first = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    name.bytes().next().is_some_and(first)
        && name
            .bytes()
            .all(|b| first(b) || b == b'-' || (underscore && b == b'_'))
}

/// One line to `out`, written at once. A closed stdout does not stop the run.
fn say(out: &mut dyn Write, line: &str) {
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

/// The label of a run that starts now, as [`main`] makes it: the UTC time.
/// For a binary that reads its own arguments and then hands its cases to
/// [`run_with`].
pub fn label_now() -> String {
    run_label(SystemTime::now())
}

/// The UTC time `t` as `YYYYMMDDtHHMMSSz`.
fn run_label(t: SystemTime) -> String {
    let secs = t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let (days, rem) = (secs / 86_400, secs % 86_400);
    let (hh, mm, ss) = (rem / 3600, rem % 3600 / 60, rem % 60);
    // days since 1970-01-01 to a date, by H. Hinnant's civil_from_days
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + u64::from(m <= 2);
    format!("{y:04}{m:02}{d:02}t{hh:02}{mm:02}{ss:02}z")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn the_run_label_is_the_utc_time() {
        let at = |s: u64| run_label(UNIX_EPOCH + Duration::from_secs(s));
        assert_eq!(at(0), "19700101t000000z");
        assert_eq!(at(951_868_799), "20000229t235959z");
        assert_eq!(at(1_798_038_586), "20261223t150946z");
        assert_eq!(at(4_107_542_400), "21000301t000000z");
        assert!(name_ok(&at(1_798_038_586), false));
    }
}
