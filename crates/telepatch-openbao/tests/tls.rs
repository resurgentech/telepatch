//! TLS roots. A local HTTPS stub with a CA generated per test; nothing here
//! dials a host other than the listener it binds, and no key is written to
//! the repo (PEM files go under `CARGO_TARGET_TMPDIR`).

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair, KeyUsagePurpose};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use telepatch::{SecretBackend, SecretError, SecretRef, SecretValue};
use telepatch_openbao::backend;

static ENV: Mutex<()> = Mutex::new(());

struct EnvGuard<'a> {
    _guard: MutexGuard<'a, ()>,
}

impl Drop for EnvGuard<'_> {
    fn drop(&mut self) {
        clear_env();
    }
}

fn env_lock() -> EnvGuard<'static> {
    let guard = ENV.lock().unwrap_or_else(|e| e.into_inner());
    clear_env();
    EnvGuard { _guard: guard }
}

fn clear_env() {
    for name in [
        "BAO_ADDR",
        "BAO_TOKEN",
        "BAO_SKIP_VERIFY",
        "BAO_CACERT",
        "BAO_CAPATH",
        "VAULT_ADDR",
        "VAULT_TOKEN",
        "VAULT_SKIP_VERIFY",
        "VAULT_CACERT",
        "VAULT_CAPATH",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
    ] {
        unsafe { std::env::remove_var(name) }
    }
}

fn set_env(name: &str, value: impl AsRef<std::ffi::OsStr>) {
    unsafe { std::env::set_var(name, value) }
}

const TOKEN: &str = "tls-stub-token";

/// A CA and a leaf for `127.0.0.1` and `localhost` signed by it.
struct Pki {
    ca_pem: String,
    leaf: CertificateDer<'static>,
    leaf_key: PrivateKeyDer<'static>,
}

fn ca_params(name: &str) -> CertificateParams {
    let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, name);
    params
}

fn pki() -> Pki {
    let ca_key = KeyPair::generate().unwrap();
    let params = ca_params("telepatch test CA");
    let ca_cert = params.self_signed(&ca_key).unwrap();
    let issuer = Issuer::new(params, ca_key);
    let leaf_key = KeyPair::generate().unwrap();
    let leaf_params =
        CertificateParams::new(vec!["127.0.0.1".to_string(), "localhost".to_string()]).unwrap();
    let leaf = leaf_params.signed_by(&leaf_key, &issuer).unwrap();
    Pki {
        ca_pem: ca_cert.pem(),
        leaf: leaf.der().clone(),
        leaf_key: PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key.serialize_der())),
    }
}

/// A CA unrelated to any stub, with its own subject name (a shared name
/// would make the verifier try its key and report BadSignature).
fn other_ca_pem() -> String {
    let key = KeyPair::generate().unwrap();
    ca_params("unrelated test CA")
        .self_signed(&key)
        .unwrap()
        .pem()
}

/// A fresh directory under the target's tmp dir for this test.
fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("openbao-tls")
        .join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write(path: &Path, text: &str) -> PathBuf {
    std::fs::write(path, text).unwrap();
    path.to_path_buf()
}

struct Stub {
    addr: String,
    /// TCP connections accepted.
    connections: Arc<AtomicUsize>,
    /// Paths of HTTP requests read after a completed handshake.
    requests: Arc<Mutex<Vec<String>>>,
}

fn serve(pki: &Pki) -> Stub {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![pki.leaf.clone()], pki.leaf_key.clone_key())
        .unwrap();
    let config = Arc::new(config);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let connections = Arc::new(AtomicUsize::new(0));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let (conns, reqs) = (Arc::clone(&connections), Arc::clone(&requests));
    thread::spawn(move || {
        for incoming in listener.incoming() {
            let Ok(sock) = incoming else { break };
            conns.fetch_add(1, Ordering::SeqCst);
            let _ = sock.set_read_timeout(Some(Duration::from_secs(2)));
            let conn = ServerConnection::new(Arc::clone(&config)).unwrap();
            let mut tls = StreamOwned::new(conn, sock);
            let mut buf = Vec::new();
            let mut tmp = [0u8; 1024];
            loop {
                match tls.read(&mut tmp) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        buf.extend_from_slice(&tmp[..n]);
                        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                }
            }
            if !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                continue;
            }
            let head = String::from_utf8_lossy(&buf);
            let path = head.split_whitespace().nth(1).unwrap_or("").to_string();
            reqs.lock().unwrap().push(path.clone());
            let (code, body) = route(&path);
            let resp = format!(
                "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = tls.write_all(resp.as_bytes());
            let _ = tls.flush();
            tls.conn.send_close_notify();
            let _ = tls.flush();
        }
    });
    Stub {
        addr: format!("https://127.0.0.1:{port}"),
        connections,
        requests,
    }
}

fn route(path: &str) -> (u16, String) {
    if path == "/v1/auth/token/lookup-self" {
        return (200, r#"{"data":{"expire_time":null}}"#.into());
    }
    if path.contains("/sys/internal/ui/mounts/") {
        return (
            200,
            r#"{"data":{"path":"kv/","options":{"version":"2"}}}"#.into(),
        );
    }
    if path == "/v1/kv/data/app" {
        return (
            200,
            r#"{"data":{"data":{"token":"tls-value"},"metadata":{}}}"#.into(),
        );
    }
    (404, "{}".into())
}

fn sref() -> SecretRef {
    SecretRef {
        scheme: "bao".into(),
        path: "kv/app".into(),
        field: "token".into(),
        var: "telegraf.influx_token".into(),
        role: "telegraf".into(),
    }
}

/// Resolve two refs against `stub` with whatever CA variables are set.
fn resolve(stub: &Stub) -> Vec<Result<SecretValue, SecretError>> {
    set_env("BAO_ADDR", &stub.addr);
    set_env("BAO_TOKEN", TOKEN);
    backend().resolve(&[sref(), sref()])
}

fn assert_accepts(got: &[Result<SecretValue, SecretError>], what: &str) {
    for r in got {
        match r {
            Ok(v) => assert!(v == &SecretValue::new("tls-value"), "{what}: wrong value"),
            Err(e) => panic!("{what}: rejected: {e}"),
        }
    }
}

fn err_text(got: &Result<SecretValue, SecretError>) -> String {
    match got {
        Err(e) => e.to_string(),
        Ok(_) => "ok".into(),
    }
}

fn assert_untrusted(got: &[Result<SecretValue, SecretError>], what: &str) {
    for r in got {
        let msg = err_text(r);
        assert!(msg.contains("UnknownIssuer"), "{what}: {msg}");
        assert!(msg.contains("BAO_CACERT"), "{what}: no hint: {msg}");
    }
}

#[test]
fn bao_cacert_trusts_the_ca() {
    let _env = env_lock();
    let pki = pki();
    let stub = serve(&pki);
    let dir = scratch("bao_cacert");
    set_env("BAO_CACERT", write(&dir.join("ca.pem"), &pki.ca_pem));
    let got = resolve(&stub);
    assert_accepts(&got, "BAO_CACERT");
    assert_eq!(
        stub.requests.lock().unwrap().as_slice(),
        [
            "/v1/auth/token/lookup-self",
            "/v1/sys/internal/ui/mounts/kv/app",
            "/v1/kv/data/app",
        ]
    );
}

#[test]
fn no_ca_variable_rejects_and_names_the_variables() {
    let _env = env_lock();
    let stub = serve(&pki());
    let got = resolve(&stub);
    assert_untrusted(&got, "no CA");
    let msg = err_text(&got[0]);
    assert!(
        msg.contains(
            "; the server's CA is not trusted: set BAO_CACERT (or BAO_CAPATH) to it, \
             or add it to the system trust store"
        ),
        "{msg}"
    );
    assert!(stub.requests.lock().unwrap().is_empty());
}

#[test]
fn vault_cacert_alone_accepts_and_bao_cacert_wins() {
    let _env = env_lock();
    let pki = pki();
    let stub = serve(&pki);
    let dir = scratch("vault_cacert");
    let ca = write(&dir.join("ca.pem"), &pki.ca_pem);
    let other = write(&dir.join("other.pem"), &other_ca_pem());
    set_env("VAULT_CACERT", &ca);
    assert_accepts(&resolve(&stub), "VAULT_CACERT");
    set_env("BAO_CACERT", &other);
    assert_untrusted(&resolve(&stub), "BAO_CACERT beats VAULT_CACERT");
}

#[test]
fn bao_capath_accepts_and_the_file_wins() {
    let _env = env_lock();
    let pki = pki();
    let stub = serve(&pki);
    let dir = scratch("bao_capath");
    let cas = dir.join("cas");
    std::fs::create_dir_all(&cas).unwrap();
    write(&cas.join("ca.pem"), &pki.ca_pem);
    write(&cas.join("README"), "not a certificate\n");
    std::fs::create_dir_all(cas.join("nested")).unwrap();
    set_env("BAO_CAPATH", &cas);
    assert_accepts(&resolve(&stub), "BAO_CAPATH");
    let other = write(&dir.join("other.pem"), &other_ca_pem());
    set_env("BAO_CACERT", &other);
    assert_untrusted(&resolve(&stub), "BAO_CACERT beats BAO_CAPATH");
}

#[test]
fn vault_cacert_beats_bao_capath() {
    let _env = env_lock();
    let pki = pki();
    let stub = serve(&pki);
    let dir = scratch("vault_vs_bao_capath");
    let cas = dir.join("cas");
    std::fs::create_dir_all(&cas).unwrap();
    write(&cas.join("ca.pem"), &pki.ca_pem);
    let other = write(&dir.join("other.pem"), &other_ca_pem());
    set_env("BAO_CAPATH", &cas);
    set_env("VAULT_CACERT", &other);
    assert_untrusted(&resolve(&stub), "VAULT_CACERT beats BAO_CAPATH");
}

#[test]
fn ssl_cert_file_reaches_the_system_root_loader() {
    let _env = env_lock();
    let pki = pki();
    let stub = serve(&pki);
    let dir = scratch("ssl_cert_file");
    set_env("SSL_CERT_FILE", write(&dir.join("ca.pem"), &pki.ca_pem));
    assert_accepts(&resolve(&stub), "SSL_CERT_FILE");
}

#[test]
fn skip_verify_accepts_without_a_ca() {
    let _env = env_lock();
    let stub = serve(&pki());
    set_env("BAO_SKIP_VERIFY", "1");
    assert_accepts(&resolve(&stub), "BAO_SKIP_VERIFY");
    assert_eq!(
        backend().warnings(),
        vec!["openbao: certificate verification is OFF (BAO_SKIP_VERIFY)".to_string()]
    );
}

#[test]
fn skip_verify_does_not_read_the_ca_variables() {
    let _env = env_lock();
    let stub = serve(&pki());
    set_env("BAO_SKIP_VERIFY", "1");
    set_env("BAO_CACERT", "/nonexistent/tp-openbao/ca.pem");
    assert_accepts(&resolve(&stub), "skip-verify ignores BAO_CACERT");
}

#[test]
fn unusable_ca_file_fails_every_ref_before_any_request() {
    let _env = env_lock();
    let stub = serve(&pki());
    let dir = scratch("unusable");
    let missing = dir.join("missing.pem");
    set_env("BAO_CACERT", &missing);
    let got = resolve(&stub);
    assert_eq!(got.len(), 2);
    for r in &got {
        let Err(e) = r else {
            panic!("missing CA file accepted")
        };
        assert!(e.is_bare(), "not bare: {e}");
        let msg = e.to_string();
        let want = format!("openbao: BAO_CACERT={}: ", missing.display());
        assert!(msg.starts_with(&want), "{msg}");
        assert!(msg.len() > want.len(), "no io error: {msg}");
    }

    let empty = write(&dir.join("empty.pem"), "nothing here\n");
    set_env("BAO_CACERT", &empty);
    let got = resolve(&stub);
    for r in &got {
        let Err(e) = r else {
            panic!("empty CA file accepted")
        };
        assert!(e.is_bare(), "not bare: {e}");
        assert_eq!(
            e.to_string(),
            format!(
                "openbao: BAO_CACERT={}: no certificate in file",
                empty.display()
            )
        );
    }

    thread::sleep(Duration::from_millis(50));
    assert_eq!(stub.connections.load(Ordering::SeqCst), 0, "connected");
    assert!(stub.requests.lock().unwrap().is_empty());
}

#[test]
fn ca_dir_with_no_certificate_fails() {
    let _env = env_lock();
    let stub = serve(&pki());
    let dir = scratch("empty_dir");
    write(&dir.join("README"), "not a certificate\n");
    set_env("VAULT_CAPATH", &dir);
    let got = resolve(&stub);
    for r in &got {
        let Err(e) = r else {
            panic!("empty CA dir accepted")
        };
        assert!(e.is_bare(), "not bare: {e}");
        assert_eq!(
            e.to_string(),
            format!(
                "openbao: VAULT_CAPATH={}: no certificate in directory",
                dir.display()
            )
        );
    }
    thread::sleep(Duration::from_millis(50));
    assert_eq!(stub.connections.load(Ordering::SeqCst), 0, "connected");
}
