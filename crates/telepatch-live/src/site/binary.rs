//! Where a case finds the built site binary, `live-site`: beside the
//! runner, where `just test-live` and `just live-bin` put it, or the file
//! `TP_LIVE_SITE` names.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// The variable that names another site binary.
pub const SITE_ENV: &str = "TP_LIVE_SITE";
/// The site binary's file name beside the runner.
const SITE_NAME: &str = "live-site";

/// The path of the site binary: the file `TP_LIVE_SITE` names, or else
/// `live-site` beside the running binary. The path is whole, from the root.
/// When no file is there, the error is one line that names the path and says
/// how to build the binary.
pub fn binary() -> Result<PathBuf, String> {
    match std::env::var_os(SITE_ENV).filter(|v| !v.is_empty()) {
        Some(named) => binary_from(Some(&named), Path::new("")),
        None => {
            let runner = std::env::current_exe()
                .map_err(|e| format!("cannot find this binary's path: {e}"))?;
            binary_from(None, &runner)
        }
    }
}

/// [`binary`] for a variable's value of `named` and a runner at `runner`.
/// A value that is empty names nothing.
fn binary_from(named: Option<&OsStr>, runner: &Path) -> Result<PathBuf, String> {
    let path = match named.filter(|v| !v.is_empty()) {
        Some(p) => PathBuf::from(p),
        None => runner.parent().unwrap_or(Path::new("/")).join(SITE_NAME),
    };
    // a name with no directory in it would be looked up on PATH when started
    let path = std::path::absolute(&path).unwrap_or(path);
    if !path.is_file() {
        return Err(format!(
            "no site binary at {}: build it with just live-bin or just test-live, or name one in {SITE_ENV}",
            path.display()
        ));
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    /// A directory that holds a runner, and its path as the runner sees it.
    fn runner_dir() -> (tempfile::TempDir, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().canonicalize().unwrap();
        std::fs::write(p.join("live"), "a stand-in for the runner\n").unwrap();
        (d, p)
    }

    #[test]
    fn with_no_name_given_it_is_the_file_live_site_beside_the_runner() {
        let (_d, dir) = runner_dir();
        std::fs::write(dir.join("live-site"), "a stand-in for the site\n").unwrap();
        assert_eq!(
            binary_from(None, &dir.join("live")),
            Ok(dir.join("live-site"))
        );
        // a variable that is set and empty names nothing
        assert_eq!(
            binary_from(Some(OsStr::new("")), &dir.join("live")),
            Ok(dir.join("live-site"))
        );
    }

    #[test]
    fn the_file_the_variable_names_is_taken_before_the_one_beside_the_runner() {
        let (_d, dir) = runner_dir();
        std::fs::write(dir.join("live-site"), "a stand-in for the site\n").unwrap();
        let (_e, elsewhere) = runner_dir();
        let named = elsewhere.join("another-site");
        std::fs::write(&named, "a stand-in for another site\n").unwrap();
        assert_eq!(
            binary_from(Some(named.as_os_str()), &dir.join("live")),
            Ok(named)
        );
    }

    #[test]
    fn with_none_beside_the_runner_the_one_line_names_the_path_and_how_to_build_it() {
        let (_d, dir) = runner_dir();
        let e = binary_from(None, &dir.join("live")).unwrap_err();
        assert_eq!(
            e,
            format!(
                "no site binary at {}/live-site: build it with just live-bin or just test-live, or name one in TP_LIVE_SITE",
                dir.display()
            )
        );
        assert!(!e.contains('\n'), "one line: {e}");
    }

    #[test]
    fn a_named_file_that_is_not_there_is_the_error_and_the_one_beside_is_not_taken() {
        let (_d, dir) = runner_dir();
        std::fs::write(dir.join("live-site"), "a stand-in for the site\n").unwrap();
        let named = dir.join("no-such-site");
        let e = binary_from(Some(named.as_os_str()), &dir.join("live")).unwrap_err();
        assert!(
            e.starts_with(&format!("no site binary at {}: ", named.display())),
            "{e}"
        );
        assert!(e.ends_with("or name one in TP_LIVE_SITE"), "{e}");
    }

    #[test]
    fn a_directory_of_that_name_is_not_a_site_binary() {
        let (_d, dir) = runner_dir();
        std::fs::create_dir(dir.join("live-site")).unwrap();
        let e = binary_from(None, &dir.join("live")).unwrap_err();
        assert!(e.starts_with("no site binary at "), "{e}");
    }

    #[test]
    fn a_named_path_from_the_start_directory_comes_back_whole() {
        // the tests of a package start in its directory, where this file is
        let got = binary_from(Some(OsStr::new("Cargo.toml")), Path::new("/nowhere/live")).unwrap();
        assert!(got.is_absolute(), "{}", got.display());
        assert_eq!(got, std::env::current_dir().unwrap().join("Cargo.toml"));
    }

    #[test]
    fn the_variable_is_tp_live_site() {
        assert_eq!(SITE_ENV, "TP_LIVE_SITE");
    }
}
