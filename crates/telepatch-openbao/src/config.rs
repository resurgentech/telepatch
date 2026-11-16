//! Address and TLS settings from the environment. Read when a run resolves,
//! not when [`crate::backend`] is built.

use telepatch::SecretError;
use ureq::tls::{Certificate, PemItem};

/// `BAO_ADDR`, then `VAULT_ADDR`. No default host.
pub fn address() -> Result<String, SecretError> {
    match first_env(&["BAO_ADDR", "VAULT_ADDR"]) {
        Some(addr) => Ok(addr.trim_end_matches('/').to_string()),
        None => Err(SecretError::bare(
            "openbao: no address: set BAO_ADDR or VAULT_ADDR",
        )),
    }
}

/// Which skip-verify variable is on, if either. `BAO_SKIP_VERIFY` wins.
pub fn skip_var() -> Option<&'static str> {
    if truthy("BAO_SKIP_VERIFY") {
        Some("BAO_SKIP_VERIFY")
    } else if truthy("VAULT_SKIP_VERIFY") {
        Some("VAULT_SKIP_VERIFY")
    } else {
        None
    }
}

pub fn skip_warning() -> Option<String> {
    skip_var().map(|name| format!("openbao: certificate verification is OFF ({name})"))
}

/// What the client trusts. Chosen once per resolve.
pub enum Trust {
    /// `*_SKIP_VERIFY` is on.
    Off,
    /// Only these roots: a CA file, a CA directory, or the system store.
    Roots(Vec<Certificate<'static>>),
    /// ureq's bundled Mozilla roots: the system store had none.
    WebPki,
}

/// Skip-verify, else `BAO_CACERT`/`VAULT_CACERT`, else
/// `BAO_CAPATH`/`VAULT_CAPATH`, else the system roots, else Mozilla's.
/// The file wins over the directory whichever prefix each uses, as the bao
/// CLI resolves each variable and then prefers the file. A CA variable that
/// is set but yields no certificate is an error, not a fallback.
pub fn trust() -> Result<Trust, SecretError> {
    if skip_var().is_some() {
        return Ok(Trust::Off);
    }
    if let Some((name, path)) = first_named(&["BAO_CACERT", "VAULT_CACERT"]) {
        return ca_file(name, &path).map(Trust::Roots);
    }
    if let Some((name, path)) = first_named(&["BAO_CAPATH", "VAULT_CAPATH"]) {
        return ca_dir(name, &path).map(Trust::Roots);
    }
    // Honours SSL_CERT_FILE / SSL_CERT_DIR, then the distro bundle. Partial
    // load errors are ignored: whatever loaded is used.
    let native = rustls_native_certs::load_native_certs();
    if native.certs.is_empty() {
        return Ok(Trust::WebPki);
    }
    Ok(Trust::Roots(
        native
            .certs
            .iter()
            .map(|der| Certificate::from_der(der.as_ref()).to_owned())
            .collect(),
    ))
}

fn ca_error(name: &str, path: &str, why: impl std::fmt::Display) -> SecretError {
    SecretError::bare(format!("openbao: {name}={path}: {why}"))
}

/// Every certificate in the PEM file, and only those.
fn ca_file(name: &str, path: &str) -> Result<Vec<Certificate<'static>>, SecretError> {
    let bytes = std::fs::read(path).map_err(|e| ca_error(name, path, e))?;
    let certs = pem_certs(&bytes).map_err(|e| ca_error(name, path, e))?;
    if certs.is_empty() {
        return Err(ca_error(name, path, "no certificate in file"));
    }
    Ok(certs)
}

/// Every certificate in every regular file directly in the directory (no
/// recursion; symlinks to files count, as in `/etc/ssl/certs`). A file that
/// cannot be read or holds no certificate is skipped.
fn ca_dir(name: &str, path: &str) -> Result<Vec<Certificate<'static>>, SecretError> {
    let entries = std::fs::read_dir(path).map_err(|e| ca_error(name, path, e))?;
    let mut files: Vec<_> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file())
        .collect();
    files.sort();
    let certs: Vec<_> = files
        .iter()
        .filter_map(|f| std::fs::read(f).ok())
        .filter_map(|bytes| pem_certs(&bytes).ok())
        .flatten()
        .collect();
    if certs.is_empty() {
        return Err(ca_error(name, path, "no certificate in directory"));
    }
    Ok(certs)
}

fn pem_certs(bytes: &[u8]) -> Result<Vec<Certificate<'static>>, ureq::Error> {
    let mut certs = Vec::new();
    for item in ureq::tls::parse_pem(bytes) {
        if let PemItem::Certificate(cert) = item? {
            certs.push(cert);
        }
    }
    Ok(certs)
}

fn first_env(names: &[&'static str]) -> Option<String> {
    first_named(names).map(|(_, value)| value)
}

/// The first variable that is set and non-empty, with its name.
fn first_named(names: &[&'static str]) -> Option<(&'static str, String)> {
    names.iter().find_map(|name| {
        std::env::var(name)
            .ok()
            .filter(|v| !v.is_empty())
            .map(|v| (*name, v))
    })
}

/// Go's `strconv.ParseBool` true values: `1`, `t`, `T`, `true`, `TRUE`, `True`.
fn truthy(name: &str) -> bool {
    std::env::var(name)
        .ok()
        .is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "t" | "true"))
}
