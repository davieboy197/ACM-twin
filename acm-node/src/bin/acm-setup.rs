//! `acm-setup` — first-run setup for ACM-twin (v0.1.0).
//!
//! One command that turns a fresh machine into a Twin machine:
//!
//! 1. Generates a Twin — a long-term Ed25519 identity
//!    ([`TwinIdentity::generate`]).
//! 2. Stores the keys in the OS keychain via `acm-twin::keychain`
//!    (macOS Keychain, Windows Credential Manager, Linux Secret
//!    Service). Where no keychain exists — headless Linux, for
//!    example — it uses the encrypted-file fallback instead
//!    (Argon2id + XChaCha20-Poly1305 over a [`TwinExport`],
//!    protected by a passphrase the user chooses). The backend
//!    actually used is recorded in the setup state, so `status`
//!    can say which one it was.
//! 3. Signs and saves the Twin's manifest (`twin-manifest.json`)
//!    and a small state file (`setup.json`) in the ACM data
//!    directory. The state file holds the Twin id and the backend
//!    — never a private key.
//! 4. Walks the user through pairing a second device, using the
//!    existing pairing-code flow ([`PairingSession`]): a fresh
//!    6-digit code, a confirm step, and a signed-handshake check
//!    proving this Twin's key can answer a challenge. That is a
//!    local rehearsal of the code + handshake — the real
//!    two-device pairing still happens over iroh with
//!    `node listen` / `node send`, and `pair` prints the exact
//!    commands for it.
//!
//! Safe to re-run: if a Twin is already set up in the data
//! directory, `run` says so and changes nothing — keys are never
//! overwritten silently. If the state file exists but the keys
//! cannot be loaded, setup refuses and explains why instead of
//! creating a second Twin on top of the first.
//!
//! Usage:
//! ```text
//! acm-setup [--data-dir PATH] [--yes] [--name NAME] [run|status|pair]
//! acm-setup --export-node-key PATH run
//! ```
//!
//! - `run` (default): interactive first-run setup.
//! - `status`: show the Twin id, backend, and manifest check.
//! - `pair`: pairing walkthrough (code + handshake rehearsal,
//!   then the real two-device commands).
//!
//! Flags:
//! - `--data-dir PATH`: use this directory instead of the
//!   platform data directory (`$ACM_TWIN_HOME` also works).
//! - `--yes`: non-interactive; defaults are accepted, and the
//!   fallback passphrase comes from `$ACM_SETUP_PASSPHRASE`
//!   (required when no keychain is available).
//! - `--name NAME`: display name for the Twin profile
//!   (default `Alex`).
//! - `--export-node-key PATH`: also write the 64-byte `twin.key`
//!   file the `node` binary reads, mode 0600. This is an interim
//!   bridge only: `node` in v0.1.0 reads its key from that file
//!   and cannot read the keychain yet, so without the export the
//!   node runs under a different Twin. The file holds private
//!   keys in the clear — keep it on this machine, never share
//!   it — and a future release removes the need for it once the
//!   node loads its keys from the keychain.
//!
//! Data directory (no `--data-dir` / `$ACM_TWIN_HOME`):
//! - Linux: `$XDG_DATA_HOME/acm-twin`, else
//!   `~/.local/share/acm-twin`
//! - macOS: `~/Library/Application Support/acm-twin`
//! - Windows: `%LOCALAPPDATA%\acm-twin`
//!
//! No cloud anywhere in this flow: keys stay on this machine,
//! in the keychain or an encrypted file. No model is downloaded.
//! No face-recognition code, templates or embeddings exist here
//! — biometric unlock stays OS-gated only (see
//! `acm-twin::keychain::BiometricGate`).

use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use acm_core::{DeviceId, TrustLevel};
use acm_net::PairingSession;
use acm_twin::keychain::{
    detect_backend, load_recovery_key, load_twin_key, load_twin_keys_file, store_recovery_key,
    store_twin_key, store_twin_keys_file, StorageBackend,
};
use acm_twin::{
    PairedDevice, TwinContext, TwinError, TwinExport, TwinIdentity, TwinManifest, TwinProfile,
};
use serde::{Deserialize, Serialize};

/// Keychain service name: groups this app's entries in the
/// platform credential store.
const SERVICE: &str = "acm-twin";

const STATE_FILE: &str = "setup.json";
const MANIFEST_FILE: &str = "twin-manifest.json";
const FALLBACK_FILE: &str = "twin-keys.acm";

/// Minimum passphrase length for the encrypted-file fallback.
/// The export module enforces nothing itself; this is setup's
/// own rule, so a one-character passphrase cannot silently
/// protect a Twin.
const MIN_PASSPHRASE_LEN: usize = 8;

/// A Twin is already set up in this data directory.
const ALREADY_SETUP_HINT: &str =
    "run `acm-setup status` to see it, or use a fresh --data-dir for a second Twin";

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Errors from setup. Messages never carry key material.
#[derive(Debug)]
enum SetupError {
    /// A Twin already exists here; setup will not overwrite it.
    AlreadySetup(String),
    /// No Twin has been set up in this data directory yet.
    NoSetup,
    /// The state file exists but cannot be read as setup state.
    StateCorrupt(String),
    /// The state says a Twin exists, but its keys cannot be loaded.
    KeysMissing(String),
    PassphraseTooShort,
    PassphraseMismatch,
    PairingFailed(String),
    Io(io::Error),
    Json(serde_json::Error),
    Keychain(acm_twin::keychain::KeychainError),
    Twin(TwinError),
}

impl std::fmt::Display for SetupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SetupError::AlreadySetup(msg) => write!(f, "a Twin is already set up here: {msg}"),
            SetupError::NoSetup => write!(
                f,
                "no Twin is set up in this data directory yet — run `acm-setup` first"
            ),
            SetupError::StateCorrupt(msg) => write!(f, "setup state is unreadable: {msg}"),
            SetupError::KeysMissing(msg) => write!(f, "Twin keys could not be loaded: {msg}"),
            SetupError::PassphraseTooShort => write!(
                f,
                "passphrase is too short: at least {MIN_PASSPHRASE_LEN} characters"
            ),
            SetupError::PassphraseMismatch => {
                write!(f, "passphrases did not match — try again")
            }
            SetupError::PairingFailed(msg) => write!(f, "pairing walkthrough failed: {msg}"),
            SetupError::Io(e) => write!(f, "I/O error: {e}"),
            SetupError::Json(e) => write!(f, "bad JSON: {e}"),
            SetupError::Keychain(e) => write!(f, "key storage failed: {e}"),
            SetupError::Twin(e) => write!(f, "Twin error: {e}"),
        }
    }
}

impl std::error::Error for SetupError {}

impl From<io::Error> for SetupError {
    fn from(e: io::Error) -> Self {
        SetupError::Io(e)
    }
}

impl From<serde_json::Error> for SetupError {
    fn from(e: serde_json::Error) -> Self {
        SetupError::Json(e)
    }
}

impl From<acm_twin::keychain::KeychainError> for SetupError {
    fn from(e: acm_twin::keychain::KeychainError) -> Self {
        SetupError::Keychain(e)
    }
}

impl From<TwinError> for SetupError {
    fn from(e: TwinError) -> Self {
        SetupError::Twin(e)
    }
}

/// What `run` recorded about this machine's Twin. Holds no keys.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct SetupState {
    version: u32,
    twin_id: String,
    /// `"keychain"` or `"encrypted-file"`.
    backend: String,
    profile_name: String,
    created_at_unix: u64,
    manifest_file: String,
    fallback_file: Option<String>,
}

impl SetupState {
    fn backend(&self) -> StorageBackend {
        if self.backend == "keychain" {
            StorageBackend::Keychain
        } else {
            StorageBackend::EncryptedFile
        }
    }
}

fn backend_name(backend: StorageBackend) -> &'static str {
    match backend {
        StorageBackend::Keychain => "keychain",
        StorageBackend::EncryptedFile => "encrypted-file",
    }
}

// ── Data directory ────────────────────────────────────────────────

/// The ACM data directory: an explicit override, else
/// `$ACM_TWIN_HOME`, else the platform data directory.
fn resolve_data_dir(cli_override: Option<&Path>) -> Result<PathBuf, SetupError> {
    if let Some(p) = cli_override {
        return Ok(p.to_path_buf());
    }
    if let Ok(p) = env::var("ACM_TWIN_HOME") {
        if !p.trim().is_empty() {
            return Ok(PathBuf::from(p));
        }
    }
    #[cfg(windows)]
    {
        if let Ok(p) = env::var("LOCALAPPDATA") {
            if !p.is_empty() {
                return Ok(PathBuf::from(p).join("acm-twin"));
            }
        }
        if let Ok(p) = env::var("APPDATA") {
            if !p.is_empty() {
                return Ok(PathBuf::from(p).join("acm-twin"));
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = env::var("HOME") {
            return Ok(PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("acm-twin"));
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        if let Ok(p) = env::var("XDG_DATA_HOME") {
            if !p.trim().is_empty() {
                return Ok(PathBuf::from(p).join("acm-twin"));
            }
        }
        if let Ok(home) = env::var("HOME") {
            return Ok(PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("acm-twin"));
        }
    }
    Err(SetupError::KeysMissing(
        "cannot find a home directory for ACM-twin data — set --data-dir or $ACM_TWIN_HOME"
            .to_string(),
    ))
}

// ── Passphrase prompting ──────────────────────────────────────────

/// Read one line from stdin, without echoing it, on Unix.
/// Falls back to a plain (echoing) read when stdin is not a
/// terminal — for example when piped — and on non-Unix systems,
/// where it prints a warning first.
fn read_passphrase(prompt: &str) -> Result<String, SetupError> {
    print!("{prompt}");
    let _ = io::stdout().flush();
    #[cfg(unix)]
    {
        let line = read_line_no_echo()?;
        println!();
        Ok(line.trim_end_matches(['\r', '\n']).to_string())
    }
    #[cfg(not(unix))]
    {
        eprintln!("(note: your passphrase will be visible while you type it on this platform)");
        let mut line = String::new();
        io::stdin().read_line(&mut line)?;
        Ok(line.trim_end_matches(['\r', '\n']).to_string())
    }
}

#[cfg(unix)]
fn read_line_no_echo() -> Result<String, SetupError> {
    use std::os::unix::io::AsRawFd;
    let fd = io::stdin().as_raw_fd();
    // SAFETY: tcgetattr/tcsetattr on stdin's fd with a valid
    // termios struct; the original settings are restored before
    // this function returns, on every path.
    unsafe {
        let mut old: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(fd, &mut old) != 0 {
            // Not a terminal (piped input, for example): plain read.
            let mut line = String::new();
            io::stdin().read_line(&mut line)?;
            return Ok(line);
        }
        let mut new = old;
        new.c_lflag &= !libc::ECHO;
        libc::tcsetattr(fd, libc::TCSANOW, &new);
        let mut line = String::new();
        let result = io::stdin().read_line(&mut line);
        libc::tcsetattr(fd, libc::TCSANOW, &old);
        result?;
        Ok(line)
    }
}

/// Ask for a passphrase twice and check they match and are long
/// enough. Used only for the encrypted-file fallback.
fn prompt_new_passphrase() -> Result<String, SetupError> {
    let first =
        read_passphrase("Choose a passphrase to protect your Twin keys (at least 8 characters): ")?;
    if first.len() < MIN_PASSPHRASE_LEN {
        return Err(SetupError::PassphraseTooShort);
    }
    let second = read_passphrase("Type the passphrase again to confirm: ")?;
    if first != second {
        return Err(SetupError::PassphraseMismatch);
    }
    Ok(first)
}

/// The fallback passphrase for non-interactive runs, from the
/// environment. Deliberately not a CLI flag: a passphrase on a
/// command line ends up in shell history and process listings.
fn env_passphrase() -> Option<String> {
    env::var("ACM_SETUP_PASSPHRASE")
        .ok()
        .filter(|p| !p.is_empty())
}

/// Whether the encrypted-file fallback is forced even when a
/// keychain exists. Escape hatch for headless servers whose
/// keychain exists but is unusable unattended.
fn force_file_fallback() -> bool {
    env::var("ACM_SETUP_FORCE_FILE")
        .map(|v| v == "1")
        .unwrap_or(false)
}

fn prompt_line(prompt: &str) -> Result<String, SetupError> {
    print!("{prompt}");
    let _ = io::stdout().flush();
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    Ok(line.trim().to_string())
}

// ── Setup state ───────────────────────────────────────────────────

fn state_path(dir: &Path) -> PathBuf {
    dir.join(STATE_FILE)
}

fn manifest_path(dir: &Path) -> PathBuf {
    dir.join(MANIFEST_FILE)
}

fn fallback_path(dir: &Path) -> PathBuf {
    dir.join(FALLBACK_FILE)
}

/// Load the setup state, if this data directory has one.
/// `Ok(None)` means "never set up". A present-but-unreadable
/// file is an error, never silently treated as "not set up" —
/// that is what would let a second Twin overwrite the first.
fn load_state(dir: &Path) -> Result<Option<SetupState>, SetupError> {
    let path = state_path(dir);
    if !path.exists() {
        return Ok(None);
    }
    let text = fs::read_to_string(&path)
        .map_err(|e| SetupError::StateCorrupt(format!("cannot read {}: {e}", path.display())))?;
    let state: SetupState = serde_json::from_str(&text).map_err(|e| {
        SetupError::StateCorrupt(format!("{} is not valid setup state: {e}", path.display()))
    })?;
    if state.version != 1 {
        return Err(SetupError::StateCorrupt(format!(
            "{} has unsupported setup version {}",
            path.display(),
            state.version
        )));
    }
    Ok(Some(state))
}

/// Write the state file, refusing to clobber an existing one.
/// Callers check for an existing Twin first; this is the second
/// line of defence against overwriting.
fn save_state(dir: &Path, state: &SetupState) -> Result<(), SetupError> {
    let path = state_path(dir);
    let json = serde_json::to_string_pretty(state)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|e| {
            SetupError::Io(io::Error::new(
                e.kind(),
                format!("cannot create {}: {e}", path.display()),
            ))
        })?;
    file.write_all(json.as_bytes())?;
    Ok(())
}

/// The device label recorded in the manifest: the machine's
/// hostname when one is known, else a generic label. This is a
/// label, not an identity — the Twin id is the key.
fn this_device_label() -> String {
    env::var("HOSTNAME")
        .or_else(|_| env::var("COMPUTERNAME"))
        .ok()
        .filter(|h| !h.trim().is_empty())
        .unwrap_or_else(|| "this-device".to_string())
}

// ── Storing and loading a Twin ────────────────────────────────────

/// Which backend will hold the keys: the OS keychain when one
/// is available, else the encrypted-file fallback — unless the
/// operator forced the file fallback (see `force_file_fallback`).
fn pick_backend() -> StorageBackend {
    if force_file_fallback() {
        StorageBackend::EncryptedFile
    } else {
        detect_backend()
    }
}

/// Store a Twin's keys under `backend`, and write its signed
/// manifest next to the state. Returns the manifest, for the
/// caller to keep or print. The fallback file is refused if one
/// already exists — storing must never silently replace keys.
fn store_twin(
    dir: &Path,
    twin: &TwinIdentity,
    profile_name: &str,
    backend: StorageBackend,
    passphrase: Option<&str>,
) -> Result<TwinManifest, SetupError> {
    let manifest = twin.sign_manifest(
        TwinProfile::new(profile_name),
        TwinContext::new(),
        vec![PairedDevice::new(
            DeviceId(this_device_label()),
            TrustLevel::Paired,
            &this_device_label(),
        )],
    )?;
    match backend {
        StorageBackend::Keychain => {
            store_twin_key(SERVICE, &twin.twin_id(), &twin.signing_private_key_bytes())?;
            store_recovery_key(SERVICE, &twin.twin_id(), &twin.recovery_private_key_bytes())?;
        }
        StorageBackend::EncryptedFile => {
            let passphrase = passphrase.ok_or_else(|| {
                SetupError::KeysMissing(
                    "no passphrase supplied for the encrypted-file fallback — \
                     set $ACM_SETUP_PASSPHRASE or run interactively"
                        .to_string(),
                )
            })?;
            let path = fallback_path(dir);
            if path.exists() {
                return Err(SetupError::AlreadySetup(format!(
                    "key file {} already exists; {ALREADY_SETUP_HINT}",
                    path.display()
                )));
            }
            let export = TwinExport {
                signing_private_key: twin.signing_private_key_bytes(),
                recovery_private_key: twin.recovery_private_key_bytes(),
                manifest: manifest.clone(),
            };
            store_twin_keys_file(&path, passphrase, &export)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
            }
        }
    }
    let manifest_json = serde_json::to_string_pretty(&manifest)?;
    fs::write(manifest_path(dir), manifest_json)?;
    Ok(manifest)
}

/// Load the Twin recorded in `state`, if its keys are still
/// there. `Ok(None)` means "no setup state at all".
/// Fails — rather than returning a different Twin — when the
/// state exists but the keys cannot be loaded.
fn load_existing_twin(
    dir: &Path,
    passphrase: Option<&str>,
) -> Result<Option<TwinIdentity>, SetupError> {
    let Some(state) = load_state(dir)? else {
        return Ok(None);
    };
    let twin_id = &state.twin_id;
    let twin = match state.backend() {
        StorageBackend::Keychain => {
            let signing =
                load_twin_key(SERVICE, &acm_twin::TwinId(twin_id.clone())).map_err(|e| {
                    SetupError::KeysMissing(format!(
                        "keychain has no signing key for Twin {twin_id}: {e}"
                    ))
                })?;
            let recovery =
                load_recovery_key(SERVICE, &acm_twin::TwinId(twin_id.clone())).map_err(|e| {
                    SetupError::KeysMissing(format!(
                        "keychain has no recovery key for Twin {twin_id}: {e}"
                    ))
                })?;
            TwinIdentity::from_private_keys(&signing, &recovery)?
        }
        StorageBackend::EncryptedFile => {
            let passphrase = passphrase.ok_or_else(|| {
                SetupError::KeysMissing(
                    "this Twin's keys are in the encrypted-file fallback — \
                     supply its passphrase with $ACM_SETUP_PASSPHRASE or run interactively"
                        .to_string(),
                )
            })?;
            let export = load_twin_keys_file(&fallback_path(dir), passphrase)
                .map_err(|e| SetupError::KeysMissing(format!("cannot unlock the key file: {e}")))?;
            TwinIdentity::from_private_keys(
                &export.signing_private_key,
                &export.recovery_private_key,
            )?
        }
    };
    if twin.twin_id().0 != *twin_id {
        return Err(SetupError::KeysMissing(format!(
            "stored keys do not match the Twin id in {} — refusing to continue",
            state_path(dir).display()
        )));
    }
    Ok(Some(twin))
}

/// Create a Twin in `dir` and store it. Refuses when a Twin is
/// already set up here — re-running setup must never replace
/// keys. `passphrase` is required only for the encrypted-file
/// fallback; it is ignored when the keychain is used.
fn create_twin(
    dir: &Path,
    profile_name: &str,
    passphrase: Option<&str>,
) -> Result<SetupState, SetupError> {
    create_twin_with_backend(dir, profile_name, passphrase, pick_backend())
}

/// Create a Twin in `dir` and store it, under an explicit
/// backend. `create_twin` picks the backend from the machine;
/// tests call this directly so they never depend on whether a
/// keychain happens to exist on the test machine.
fn create_twin_with_backend(
    dir: &Path,
    profile_name: &str,
    passphrase: Option<&str>,
    backend: StorageBackend,
) -> Result<SetupState, SetupError> {
    fs::create_dir_all(dir)?;
    if let Some(existing) = load_state(dir)? {
        return Err(SetupError::AlreadySetup(format!(
            "Twin {} ({}) is already set up in {}; {ALREADY_SETUP_HINT}",
            existing.twin_id,
            backend_name(existing.backend()),
            dir.display()
        )));
    }
    if fallback_path(dir).exists() {
        return Err(SetupError::AlreadySetup(format!(
            "key file {} exists with no setup state; {ALREADY_SETUP_HINT}",
            fallback_path(dir).display()
        )));
    }
    let twin = TwinIdentity::generate();
    store_twin(dir, &twin, profile_name, backend, passphrase)?;
    let state = SetupState {
        version: 1,
        twin_id: twin.twin_id().0.clone(),
        backend: backend_name(backend).to_string(),
        profile_name: profile_name.to_string(),
        created_at_unix: now_secs(),
        manifest_file: MANIFEST_FILE.to_string(),
        fallback_file: match backend {
            StorageBackend::Keychain => None,
            StorageBackend::EncryptedFile => Some(FALLBACK_FILE.to_string()),
        },
    };
    save_state(dir, &state)?;
    Ok(state)
}

// ── Node key export (interim bridge) ──────────────────────────────

/// Write the 64-byte `twin.key` file the `node` binary reads
/// (signing seed then recovery seed), mode 0600 on Unix.
/// Opt-in only: this file holds private keys in the clear, and
/// exists solely because `node` v0.1.0 cannot read the keychain
/// yet. Callers must print the warning in `export_node_key`.
fn export_node_key(twin: &TwinIdentity, path: &Path) -> Result<(), SetupError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let mut bytes = Vec::with_capacity(64);
    bytes.extend_from_slice(&twin.signing_private_key_bytes());
    bytes.extend_from_slice(&twin.recovery_private_key_bytes());
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .map_err(|e| {
                SetupError::Io(io::Error::new(
                    e.kind(),
                    format!("cannot create {}: {e}", path.display()),
                ))
            })?;
        file.write_all(&bytes)?;
    }
    #[cfg(not(unix))]
    {
        if path.exists() {
            return Err(SetupError::AlreadySetup(format!(
                "{} already exists — will not overwrite it",
                path.display()
            )));
        }
        fs::write(path, &bytes)?;
    }
    Ok(())
}

/// The warning printed whenever a node key file is written.
/// The file holds private keys in the clear; the user must know
/// that, and that the export is an interim bridge until the
/// node loads its keys from the keychain.
fn print_node_key_warning(path: &Path) {
    println!();
    println!("  Wrote node key file: {}", path.display());
    println!("  WARNING: that file holds private keys in the clear. It exists only so");
    println!("  the `node` binary (v0.1.0) can use this same Twin — the node cannot read");
    println!("  the keychain yet. Keep it on this machine, never share it, and run the");
    println!(
        "  node with ACM_TWIN_KEY={} if it is not ./twin.key.",
        path.display()
    );
}

// ── Pairing rehearsal ─────────────────────────────────────────────

/// The signed-handshake half of pairing, run against this
/// Twin's own key: sign a fresh nonce the way a sender would,
/// then verify it the way a listener would. Proves the stored
/// Twin key can answer a pairing challenge.
fn verify_twin_handshake(twin: &TwinIdentity) -> Result<(), SetupError> {
    use acm_core::{fresh_nonce, SignedHandshake};
    let nonce = fresh_nonce();
    let handshake = SignedHandshake {
        device_id: DeviceId(twin.twin_id().0.clone()),
        public_key: twin.public_key_bytes(),
        nonce,
        signature: twin.sign_bytes(&nonce),
    };
    PairingSession::verify_handshake(&handshake)
        .map_err(|e| SetupError::PairingFailed(format!("own handshake did not verify: {e}")))?;
    // And a handshake for a different key must NOT verify under
    // this Twin's id — the negative half of the same check.
    let other = TwinIdentity::generate();
    let tampered = SignedHandshake {
        device_id: DeviceId(twin.twin_id().0.clone()),
        public_key: other.public_key_bytes(),
        nonce,
        signature: other.sign_bytes(&nonce),
    };
    if PairingSession::verify_handshake(&tampered).is_ok() {
        return Err(SetupError::PairingFailed(
            "a handshake for a different key verified — this must never happen".to_string(),
        ));
    }
    Ok(())
}

// ── Commands ──────────────────────────────────────────────────────

struct Options {
    data_dir: Option<PathBuf>,
    yes: bool,
    name: Option<String>,
    export_node_key: Option<PathBuf>,
    command: Command,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Command {
    Run,
    Status,
    Pair,
}

fn usage() -> ! {
    eprintln!("usage:");
    eprintln!("  acm-setup [--data-dir PATH] [--yes] [--name NAME] [run|status|pair]");
    eprintln!("  acm-setup --export-node-key PATH run");
    eprintln!();
    eprintln!(
        "  run     first-run setup: create a Twin, store its keys, pair a second device (default)"
    );
    eprintln!("  status  show this machine's Twin, backend, and manifest check");
    eprintln!("  pair    pairing walkthrough: 6-digit code + signed-handshake rehearsal");
    eprintln!();
    eprintln!("Data directory: --data-dir, else $ACM_TWIN_HOME, else the platform data directory.");
    eprintln!("Fallback passphrase (non-interactive): $ACM_SETUP_PASSPHRASE.");
    std::process::exit(2);
}

fn parse_args(args: &[String]) -> Options {
    let mut opts = Options {
        data_dir: None,
        yes: false,
        name: None,
        export_node_key: None,
        command: Command::Run,
    };
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        match arg.as_str() {
            "-h" | "--help" => {
                println!(
                    "acm-setup — first-run setup for ACM-twin (v{})",
                    env!("CARGO_PKG_VERSION")
                );
                println!();
                println!("Creates this machine's Twin (Ed25519 identity), stores its keys in the");
                println!("OS keychain (or an encrypted file where no keychain exists), and walks");
                println!("you through pairing a second device. Safe to re-run: an existing Twin");
                println!("is never overwritten.");
                println!();
                println!("usage:");
                println!("  acm-setup [--data-dir PATH] [--yes] [--name NAME] [run|status|pair]");
                println!("  acm-setup --export-node-key PATH run");
                std::process::exit(0);
            }
            "-V" | "--version" => {
                println!("acm-setup {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            "--yes" => opts.yes = true,
            "--data-dir" => {
                i += 1;
                opts.data_dir = Some(PathBuf::from(args.get(i).unwrap_or_else(|| usage())));
            }
            "--name" => {
                i += 1;
                opts.name = Some(args.get(i).unwrap_or_else(|| usage()).clone());
            }
            "--export-node-key" => {
                i += 1;
                opts.export_node_key = Some(PathBuf::from(args.get(i).unwrap_or_else(|| usage())));
            }
            "run" => opts.command = Command::Run,
            "status" => opts.command = Command::Status,
            "pair" => opts.command = Command::Pair,
            _ if arg.starts_with("--data-dir=") => {
                opts.data_dir = Some(PathBuf::from(&arg["--data-dir=".len()..]));
            }
            _ if arg.starts_with("--name=") => {
                opts.name = Some(arg["--name=".len()..].to_string());
            }
            _ if arg.starts_with("--export-node-key=") => {
                opts.export_node_key = Some(PathBuf::from(&arg["--export-node-key=".len()..]));
            }
            _ => usage(),
        }
        i += 1;
    }
    opts
}

/// The passphrase for the encrypted-file fallback in this run:
/// interactive prompt, or the environment in non-interactive mode.
fn fallback_passphrase(opts: &Options) -> Result<String, SetupError> {
    if opts.yes {
        return env_passphrase().ok_or_else(|| {
            SetupError::KeysMissing(
                "no keychain is available and --yes was given, but $ACM_SETUP_PASSPHRASE is not set"
                    .to_string(),
            )
        });
    }
    prompt_new_passphrase()
}

/// Load the Twin for `status` / `pair`, prompting for the
/// fallback passphrase when one is needed.
fn load_twin_for_command(dir: &Path, opts: &Options) -> Result<TwinIdentity, SetupError> {
    let state = load_state(dir)?.ok_or(SetupError::NoSetup)?;
    let passphrase = match state.backend() {
        StorageBackend::Keychain => None,
        StorageBackend::EncryptedFile => {
            if opts.yes {
                Some(env_passphrase().ok_or_else(|| {
                    SetupError::KeysMissing(
                        "this Twin's keys are in the encrypted-file fallback — \
                         set $ACM_SETUP_PASSPHRASE to unlock them"
                            .to_string(),
                    )
                })?)
            } else {
                Some(read_passphrase("Passphrase for your Twin keys: ")?)
            }
        }
    };
    load_existing_twin(dir, passphrase.as_deref())?.ok_or(SetupError::NoSetup)
}

fn print_two_device_instructions() {
    println!();
    println!("Pairing a second device for real (needs a second real machine):");
    println!("  1. On THIS device, start listening:");
    println!("       node listen");
    println!("     It prints an endpoint id and an address — keep them.");
    println!("  2. On the SECOND device, install ACM-twin and run `acm-setup` there.");
    println!("     Every device has its own Twin; pairing is what trusts them to each other.");
    println!("  3. On the second device, send a task:");
    println!("       node send <endpoint-id> <socket-addr> <task words...>");
    println!("     When it asks, type the 6-digit code shown on THIS device's screen.");
    println!("     Both sides must confirm the same code within 60 seconds.");
    println!("  The listener only runs the task after the code matches AND the sender");
    println!("  proves it holds its Twin key with a signed handshake.");
}

fn run_setup(opts: &Options) -> Result<(), SetupError> {
    let dir = resolve_data_dir(opts.data_dir.as_deref())?;
    fs::create_dir_all(&dir)?;

    // Re-run safety: an existing Twin ends the run here, with
    // nothing changed. A state file whose keys cannot be loaded
    // is an error, not an invitation to start over on top of it.
    if load_state(&dir)?.is_some() {
        let twin = load_twin_for_command(&dir, opts)?;
        let state = load_state(&dir)?.expect("state was just loaded");
        println!("This machine already has a Twin — nothing was changed.");
        println!("  Twin id: {}", twin.twin_id().0);
        println!("  backend: {}", backend_name(state.backend()));
        println!("  data directory: {}", dir.display());
        println!("  {ALREADY_SETUP_HINT}.");
        // The export flag still applies on a re-run: the user may
        // have set the Twin up first and decided to bridge to the
        // node afterwards. It writes only the key file, and never
        // touches the stored Twin.
        if let Some(path) = &opts.export_node_key {
            export_node_key(&twin, path)?;
            print_node_key_warning(path);
        }
        return Ok(());
    }

    let name = match &opts.name {
        Some(n) if !n.trim().is_empty() => n.trim().to_string(),
        _ if opts.yes => "Alex".to_string(),
        _ => {
            let answer = prompt_line("Display name for your Twin [Alex]: ")?;
            if answer.is_empty() {
                "Alex".to_string()
            } else {
                answer
            }
        }
    };

    let backend = pick_backend();
    println!("Setting up your Twin…");
    match backend {
        StorageBackend::Keychain => {
            println!("  key storage: OS keychain (macOS Keychain / Windows Credential Manager / Linux Secret Service)");
        }
        StorageBackend::EncryptedFile => {
            println!("  key storage: encrypted file (no OS keychain was found on this machine)");
            println!("  The file is protected by a passphrase only you know — lose it and the");
            println!("  keys cannot be recovered. Keep it somewhere safe, never with the file.");
        }
    }
    let passphrase = match backend {
        StorageBackend::Keychain => None,
        StorageBackend::EncryptedFile => Some(fallback_passphrase(opts)?),
    };

    let state = create_twin(&dir, &name, passphrase.as_deref())?;
    println!();
    println!("Your Twin is set up.");
    println!("  Twin id: {}", state.twin_id);
    println!("  profile name: {}", state.profile_name);
    println!("  backend: {}", state.backend);
    println!("  data directory: {}", dir.display());
    println!("  manifest: {}", manifest_path(&dir).display());
    if let Some(f) = &state.fallback_file {
        println!("  encrypted key file: {}", dir.join(f).display());
    }
    println!("  Your Twin id is public — it is the hex of your public key.");
    println!("  Your private keys never left this machine.");

    if let Some(path) = &opts.export_node_key {
        export_node_key(
            &load_existing_twin(&dir, passphrase.as_deref())?.expect("Twin was just created"),
            path,
        )?;
        print_node_key_warning(path);
    } else if !opts.yes {
        let answer = prompt_line(
            "Also write a twin.key file so `node` can use this same Twin today? [y/N]: ",
        )?;
        if answer.eq_ignore_ascii_case("y") || answer.eq_ignore_ascii_case("yes") {
            let path_answer = prompt_line("Path for twin.key [twin.key]: ")?;
            let path = if path_answer.is_empty() {
                PathBuf::from("twin.key")
            } else {
                PathBuf::from(path_answer)
            };
            export_node_key(
                &load_existing_twin(&dir, passphrase.as_deref())?.expect("Twin was just created"),
                &path,
            )?;
            println!("  Wrote node key file: {}", path.display());
            print_node_key_warning(&path);
        }
    }

    if !opts.yes {
        let answer = prompt_line("Walk through pairing a second device now? [Y/n]: ")?;
        if !(answer.eq_ignore_ascii_case("n") || answer.eq_ignore_ascii_case("no")) {
            let twin =
                load_existing_twin(&dir, passphrase.as_deref())?.expect("Twin was just created");
            run_pair_rehearsal(&twin)?;
        } else {
            println!("  Skipped. Run `acm-setup pair` whenever you are ready.");
        }
    } else {
        println!();
        println!("Next: run `acm-setup pair` to walk through pairing a second device,");
        println!("or `node listen` to start this node.");
    }
    Ok(())
}

fn run_status(opts: &Options) -> Result<(), SetupError> {
    let dir = resolve_data_dir(opts.data_dir.as_deref())?;
    let state = load_state(&dir)?.ok_or(SetupError::NoSetup)?;
    println!("Twin: {}", state.twin_id);
    println!("  profile name: {}", state.profile_name);
    println!("  backend: {}", state.backend);
    println!("  created: {} (unix time)", state.created_at_unix);
    println!("  data directory: {}", dir.display());
    println!("  manifest: {}", manifest_path(&dir).display());
    let manifest_text = fs::read_to_string(manifest_path(&dir))
        .map_err(|e| SetupError::KeysMissing(format!("cannot read the manifest: {e}")))?;
    let manifest: TwinManifest = serde_json::from_str(&manifest_text)
        .map_err(|e| SetupError::StateCorrupt(format!("manifest is not valid JSON: {e}")))?;
    match manifest.verify() {
        Ok(()) => println!("  manifest signature: OK"),
        Err(e) => println!("  manifest signature: FAILED ({e})"),
    }
    if manifest.twin_id.0 != state.twin_id {
        println!("  WARNING: manifest Twin id does not match the setup state");
    }
    match state.backend() {
        StorageBackend::Keychain => match load_existing_twin(&dir, None) {
            Ok(Some(_)) => println!("  keys in keychain: found and loadable"),
            Ok(None) => println!("  keys in keychain: no setup state (unexpected)"),
            Err(e) => println!("  keys in keychain: NOT LOADABLE ({e})"),
        },
        StorageBackend::EncryptedFile => {
            let path = fallback_path(&dir);
            if !path.exists() {
                println!("  encrypted key file: MISSING ({})", path.display());
            } else if let Some(passphrase) = env_passphrase() {
                match load_existing_twin(&dir, Some(&passphrase)) {
                    Ok(Some(_)) => println!("  keys in encrypted file: unlocked OK"),
                    Ok(None) => println!("  keys in encrypted file: no setup state (unexpected)"),
                    Err(e) => println!("  keys in encrypted file: NOT UNLOCKABLE ({e})"),
                }
            } else {
                println!("  encrypted key file: present (set $ACM_SETUP_PASSPHRASE to verify it unlocks)");
            }
        }
    }
    Ok(())
}

/// The pairing walkthrough: a fresh 6-digit code the user types
/// back, then the signed-handshake check, then the real
/// two-device commands. The code + handshake here are a local
/// rehearsal — the live pairing runs over iroh in `node`.
fn run_pair_rehearsal(twin: &TwinIdentity) -> Result<(), SetupError> {
    println!();
    println!("Pairing walkthrough — this rehearses the code + handshake the");
    println!("second device will do, so you know what to expect.");
    let mut regenerations = 0;
    let mut attempts = 0;
    let mut session = PairingSession::start();
    println!();
    println!("  Your pairing code is: {}", session.code_display());
    println!("  (On a real pairing, this code appears on the LISTENER's screen,");
    println!("   and the sender types it. It expires after 60 seconds.)");
    loop {
        let typed = prompt_line("  Type the 6-digit code shown above: ")?;
        match session.confirm(&typed) {
            Ok(()) => {
                println!("  Code confirmed — both sides showed the same code.");
                break;
            }
            Err(e) => {
                attempts += 1;
                if e.to_string().contains("expired") {
                    if regenerations >= 1 {
                        return Err(SetupError::PairingFailed(
                            "pairing codes kept expiring — run `acm-setup pair` again when you are ready".to_string(),
                        ));
                    }
                    regenerations += 1;
                    attempts = 0;
                    session = PairingSession::start();
                    println!(
                        "  That code expired (60 seconds). Fresh code: {}",
                        session.code_display()
                    );
                    continue;
                }
                if attempts >= 3 {
                    return Err(SetupError::PairingFailed(
                        "wrong code three times — run `acm-setup pair` again for a fresh code"
                            .to_string(),
                    ));
                }
                println!("  That code did not match — try again (attempt {attempts}/3).");
            }
        }
    }
    verify_twin_handshake(twin)?;
    println!("  Signed handshake verified — this Twin's key can answer a pairing challenge.");
    println!("  (A handshake for a different key was also checked, and correctly rejected.)");
    print_two_device_instructions();
    Ok(())
}

fn run_pair(opts: &Options) -> Result<(), SetupError> {
    let dir = resolve_data_dir(opts.data_dir.as_deref())?;
    let twin = load_twin_for_command(&dir, opts)?;
    println!("Pairing as Twin {}", twin.twin_id().0);
    run_pair_rehearsal(&twin)
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let opts = parse_args(&args);
    let result = match opts.command {
        Command::Run => run_setup(&opts),
        Command::Status => run_status(&opts),
        Command::Pair => run_pair(&opts),
    };
    if let Err(e) = result {
        eprintln!("acm-setup: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acm_twin::keychain::{load_twin_keys_file, store_twin_keys_file};

    const PASSPHRASE: &str = "correct horse battery staple";

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "acm-setup-test-{tag}-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn remove_dir(dir: &Path) {
        let _ = fs::remove_dir_all(dir);
    }

    /// Create a Twin in a temp dir through the encrypted-file
    /// fallback — the backend this sandbox has (no keychain) —
    /// without touching any environment variable.
    fn create_fallback(dir: &Path) -> SetupState {
        create_twin_with_backend(dir, "Alex", Some(PASSPHRASE), StorageBackend::EncryptedFile)
            .unwrap()
    }

    #[test]
    fn create_then_rerun_detects_existing_twin() {
        let dir = temp_dir("rerun");
        let state = create_fallback(&dir);
        assert_eq!(state.backend, "encrypted-file");
        assert_eq!(state.profile_name, "Alex");
        assert_eq!(state.twin_id.len(), 64);
        assert!(state_path(&dir).exists());
        assert!(manifest_path(&dir).exists());
        assert!(fallback_path(&dir).exists());

        // The manifest on disk verifies and belongs to this Twin.
        let manifest_text = fs::read_to_string(manifest_path(&dir)).unwrap();
        let manifest: TwinManifest = serde_json::from_str(&manifest_text).unwrap();
        assert!(manifest.verify().is_ok());
        assert_eq!(manifest.twin_id.0, state.twin_id);

        // Re-running setup must refuse, not replace the keys:
        // the fallback file bytes are identical afterwards.
        let before = fs::read(fallback_path(&dir)).unwrap();
        let err = create_twin(&dir, "Alex", Some(PASSPHRASE)).unwrap_err();
        assert!(matches!(err, SetupError::AlreadySetup(_)));
        let after = fs::read(fallback_path(&dir)).unwrap();
        assert_eq!(before, after);

        // The existing Twin still loads with its passphrase.
        let twin = load_existing_twin(&dir, Some(PASSPHRASE)).unwrap().unwrap();
        assert_eq!(twin.twin_id().0, state.twin_id);
        remove_dir(&dir);
    }

    #[test]
    fn state_file_never_holds_keys() {
        let dir = temp_dir("no-keys-in-state");
        let state = create_fallback(&dir);
        let twin = load_existing_twin(&dir, Some(PASSPHRASE)).unwrap().unwrap();
        let signing_hex = acm_twin::identity::hex(&twin.signing_private_key_bytes());
        let recovery_hex = acm_twin::identity::hex(&twin.recovery_private_key_bytes());
        for path in [state_path(&dir), manifest_path(&dir)] {
            let text = fs::read_to_string(&path).unwrap();
            assert!(
                !text.contains(&signing_hex),
                "private key in {}",
                path.display()
            );
            assert!(
                !text.contains(&recovery_hex),
                "private key in {}",
                path.display()
            );
        }
        // The fallback file is encrypted JSON: it must not contain
        // the Twin id in the clear either.
        let fallback = fs::read_to_string(fallback_path(&dir)).unwrap();
        assert!(fallback.contains("argon2id"));
        assert!(!fallback.contains(&state.twin_id));
        remove_dir(&dir);
    }

    #[test]
    fn wrong_passphrase_and_tamper_fail_then_repair_works() {
        let dir = temp_dir("break-repair");
        let state = create_fallback(&dir);
        // Wrong passphrase: no Twin, no garbled Twin.
        assert!(matches!(
            load_existing_twin(&dir, Some("wrong passphrase")),
            Err(SetupError::KeysMissing(_))
        ));
        // Break it: flip a byte in the middle of the file.
        let backup = fs::read(fallback_path(&dir)).unwrap();
        let mut broken = backup.clone();
        let mid = broken.len() / 2;
        broken[mid] ^= 0x01;
        fs::write(fallback_path(&dir), &broken).unwrap();
        assert!(matches!(
            load_existing_twin(&dir, Some(PASSPHRASE)),
            Err(SetupError::KeysMissing(_))
        ));
        // Repair it: restore the backup, and the same Twin loads.
        fs::write(fallback_path(&dir), &backup).unwrap();
        let twin = load_existing_twin(&dir, Some(PASSPHRASE)).unwrap().unwrap();
        assert_eq!(twin.twin_id().0, state.twin_id);
        remove_dir(&dir);
    }

    #[test]
    fn corrupt_state_is_an_error_not_a_fresh_start() {
        let dir = temp_dir("corrupt-state");
        fs::create_dir_all(&dir).unwrap();
        fs::write(state_path(&dir), "this is not json{").unwrap();
        assert!(matches!(load_state(&dir), Err(SetupError::StateCorrupt(_))));
        // Setup must not overwrite the corrupt state with a new Twin.
        assert!(matches!(
            create_twin(&dir, "Alex", Some(PASSPHRASE)),
            Err(SetupError::StateCorrupt(_))
        ));
        remove_dir(&dir);
    }

    #[test]
    fn fallback_file_without_state_refuses() {
        let dir = temp_dir("orphan-file");
        let twin = TwinIdentity::generate();
        let manifest = twin
            .sign_manifest(TwinProfile::new("Alex"), TwinContext::new(), vec![])
            .unwrap();
        let export = TwinExport {
            signing_private_key: twin.signing_private_key_bytes(),
            recovery_private_key: twin.recovery_private_key_bytes(),
            manifest,
        };
        store_twin_keys_file(&fallback_path(&dir), PASSPHRASE, &export).unwrap();
        // A key file with no setup state: setup refuses rather
        // than silently adopting or overwriting it.
        assert!(matches!(
            create_twin(&dir, "Alex", Some(PASSPHRASE)),
            Err(SetupError::AlreadySetup(_))
        ));
        // …and the orphaned file still loads with its passphrase.
        let restored = load_twin_keys_file(&fallback_path(&dir), PASSPHRASE).unwrap();
        assert_eq!(restored.manifest.twin_id, twin.twin_id());
        remove_dir(&dir);
    }

    #[test]
    fn fallback_without_passphrase_refuses() {
        let dir = temp_dir("no-passphrase");
        assert!(matches!(
            create_twin_with_backend(&dir, "Alex", None, StorageBackend::EncryptedFile),
            Err(SetupError::KeysMissing(_))
        ));
        remove_dir(&dir);
    }

    #[test]
    fn save_state_refuses_to_clobber() {
        let dir = temp_dir("no-clobber");
        let state = create_fallback(&dir);
        assert!(matches!(save_state(&dir, &state), Err(SetupError::Io(_))));
        remove_dir(&dir);
    }

    #[test]
    fn pairing_code_confirm_and_handshake_check() {
        // The rehearsal's two checks, directly: the code both
        // sides must show, and the signed handshake.
        let session = PairingSession::start();
        let shown = session.code_display().to_string();
        assert_eq!(shown.len(), 6);
        assert!(session.confirm(&shown).is_ok());
        assert!(session.confirm("000000").is_err());

        let twin = TwinIdentity::generate();
        assert!(verify_twin_handshake(&twin).is_ok());
    }

    #[test]
    fn export_node_key_roundtrip_and_no_overwrite() {
        let dir = temp_dir("export-key");
        let twin = TwinIdentity::generate();
        let path = dir.join("twin.key");
        export_node_key(&twin, &path).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().len(), 64);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let bytes = fs::read(&path).unwrap();
        let signing: [u8; 32] = bytes[0..32].try_into().unwrap();
        let recovery: [u8; 32] = bytes[32..64].try_into().unwrap();
        let rebuilt = TwinIdentity::from_private_keys(&signing, &recovery).unwrap();
        assert_eq!(rebuilt.twin_id(), twin.twin_id());
        // Exporting again to the same path refuses — no silent
        // replacement of a key file.
        assert!(matches!(
            export_node_key(&twin, &path),
            Err(SetupError::Io(_))
        ));
        remove_dir(&dir);
    }

    #[test]
    fn rerun_with_export_flag_still_exports() {
        // Regression test: `--export-node-key` used to be silently
        // ignored when the Twin already existed, so the node ended
        // up creating a different Twin instead of using setup's.
        let dir = temp_dir("rerun-export");
        let state = create_fallback(&dir);
        std::env::set_var("ACM_SETUP_PASSPHRASE", PASSPHRASE);
        let opts = Options {
            data_dir: Some(dir.clone()),
            yes: true,
            name: None,
            export_node_key: Some(dir.join("twin.key")),
            command: Command::Run,
        };
        // The Twin already exists; the export must still happen.
        run_setup(&opts).unwrap();
        let path = dir.join("twin.key");
        assert_eq!(fs::metadata(&path).unwrap().len(), 64);
        let bytes = fs::read(&path).unwrap();
        let signing: [u8; 32] = bytes[0..32].try_into().unwrap();
        let recovery: [u8; 32] = bytes[32..64].try_into().unwrap();
        let rebuilt = TwinIdentity::from_private_keys(&signing, &recovery).unwrap();
        assert_eq!(rebuilt.twin_id().0, state.twin_id);
        // Exporting again to the same path refuses — no silent
        // replacement of a key file.
        assert!(run_setup(&opts).is_err());
        std::env::remove_var("ACM_SETUP_PASSPHRASE");
        remove_dir(&dir);
    }

    #[test]
    fn data_dir_overrides_are_honoured() {
        let dir = temp_dir("datadir");
        let explicit = dir.join("custom");
        assert_eq!(resolve_data_dir(Some(&explicit)).unwrap(), explicit);
        // $ACM_TWIN_HOME beats the platform default.
        let home_dir = dir.join("twin-home");
        std::env::set_var("ACM_TWIN_HOME", &home_dir);
        assert_eq!(resolve_data_dir(None).unwrap(), home_dir);
        std::env::remove_var("ACM_TWIN_HOME");
        // $XDG_DATA_HOME beats ~/.local/share on this platform.
        let xdg = dir.join("xdg");
        std::env::set_var("XDG_DATA_HOME", &xdg);
        assert_eq!(resolve_data_dir(None).unwrap(), xdg.join("acm-twin"));
        std::env::remove_var("XDG_DATA_HOME");
        remove_dir(&dir);
    }
}
