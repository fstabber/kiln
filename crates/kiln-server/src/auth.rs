//! Pairing codes and device credentials.
//!
//! `kiln-server pair` issues a code; a client exchanges it once for a device
//! credential of its own, limited to the scopes the code carried. When the
//! server requires approval, the new credential works only after someone
//! approves the code the device shows. A credential unused for 30 days stops
//! working. Everything lives in files in the data folder, changed under a lock,
//! so the command line and the running server can each change them and a
//! revoked device loses access at its next request. Only hashes are stored.

use crate::config::write_private;
use kiln_core::remote::{Device, Scope, APPROVAL_TTL_SECS, PAIRING_CODE_TTL_SECS};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

const DEVICES_FILE: &str = "devices.json";
const CODES_FILE: &str = "pairing-codes.json";
const LOCK_FILE: &str = "auth.lock";
/// How often a device's last use is written down.
const SEEN_EVERY: u64 = 5 * 60;
/// Wrong codes allowed in [`FAILURE_WINDOW`] before pairing pauses.
const MAX_FAILURES: usize = 10;
const FAILURE_WINDOW: Duration = Duration::from_secs(60);
/// Letters of a code: no 0/O, 1/I/L or U, so it reads aloud and types cleanly.
const CODE_ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTVWXYZ23456789";
const CODE_LEN: usize = 10;
const APPROVAL_LEN: usize = 6;
const TOKEN_PREFIX: &str = "kiln_";

#[derive(Debug, Default, Serialize, Deserialize)]
struct Devices {
    devices: Vec<StoredDevice>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredDevice {
    #[serde(flatten)]
    device: Device,
    /// SHA-256 of the secret part of the token, in hex.
    secret_hash: String,
    /// While the device waits for approval: the hash of the code it shows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    approval: Option<StoredCode>,
}

impl StoredDevice {
    /// Gone for good: its approval ran out, or it went unused too long.
    fn lapsed(&self, now: u64) -> bool {
        match &self.approval {
            Some(approval) => approval.expires_at <= now,
            None => self.device.expires_at() <= now,
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Codes {
    codes: Vec<StoredCode>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredCode {
    hash: String,
    expires_at: u64,
    /// What the device paired with it may do.
    #[serde(default = "Scope::all")]
    scopes: Vec<Scope>,
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).expect("the operating system has no random numbers");
    bytes
}

pub fn random_hex<const N: usize>() -> String {
    random_bytes::<N>().iter().map(|b| format!("{b:02x}")).collect()
}

fn hash(text: &str) -> String {
    Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

/// Compare without stopping at the first difference.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn random_code(len: usize) -> String {
    // 256 is not a multiple of the alphabet; the bias is under 1% per letter.
    random_bytes::<16>()[..len].iter().map(|b| CODE_ALPHABET[usize::from(*b) % CODE_ALPHABET.len()] as char).collect()
}

/// Scopes in a stable order without repeats; every scope when none are given.
fn normalize_scopes(scopes: &[Scope]) -> Vec<Scope> {
    if scopes.is_empty() {
        return Scope::all();
    }
    let mut scopes = scopes.to_vec();
    scopes.sort();
    scopes.dedup();
    scopes
}

/// A code as typed: case, spaces and dashes do not matter.
fn normalize_code(code: &str) -> String {
    code.chars().filter(|c| c.is_ascii_alphanumeric()).map(|c| c.to_ascii_uppercase()).collect()
}

/// The files of one data folder.
pub struct Auth {
    dir: PathBuf,
    /// Devices as last read, with the file's modification time then.
    cache: Mutex<Option<(SystemTime, Vec<StoredDevice>)>>,
    failures: Mutex<Vec<Instant>>,
}

/// Holds the lock on the auth files while alive.
struct Locked(fs::File);

impl Drop for Locked {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            // SAFETY: the descriptor is owned by the open file.
            unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
        }
    }
}

/// A device credential just made.
#[derive(Debug)]
pub struct Paired {
    pub device: Device,
    pub token: String,
    /// The code the device shows until it is approved, when approval is required.
    pub approval_code: Option<String>,
}

/// Why a token is refused.
#[derive(Debug, PartialEq, Eq)]
pub enum Denied {
    /// Never issued, revoked, or lapsed.
    Unknown,
    /// Waiting for approval.
    Pending,
}

#[derive(Debug, PartialEq, Eq)]
pub enum PairError {
    /// The code is wrong, expired, or used.
    Invalid,
    TooManyAttempts,
    Io(String),
}

impl Auth {
    pub fn new(dir: &Path) -> Self {
        Self { dir: dir.to_path_buf(), cache: Mutex::new(None), failures: Mutex::new(Vec::new()) }
    }

    fn lock(&self) -> io::Result<Locked> {
        fs::create_dir_all(&self.dir)?;
        let mut options = fs::OpenOptions::new();
        options.create(true).truncate(false).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(self.dir.join(LOCK_FILE))?;
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            // SAFETY: the descriptor is owned by the open file.
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(Locked(file))
    }

    fn read<T: Default + for<'de> Deserialize<'de>>(&self, name: &str) -> io::Result<T> {
        match fs::read(self.dir.join(name)) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| {
                io::Error::other(format!("{} is damaged: {e}", self.dir.join(name).display()))
            }),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(T::default()),
            Err(e) => Err(e),
        }
    }

    fn write<T: Serialize>(&self, name: &str, value: &T) -> io::Result<()> {
        let json = serde_json::to_vec_pretty(value).map_err(io::Error::other)?;
        write_private(&self.dir.join(name), &json)
    }

    /// Issue a single-use code that works for [`PAIRING_CODE_TTL_SECS`] and
    /// pairs a device with `scopes`.
    pub fn issue_code(&self, scopes: &[Scope]) -> io::Result<(String, u64)> {
        let _lock = self.lock()?;
        let mut codes: Codes = self.read(CODES_FILE)?;
        let now = now();
        codes.codes.retain(|code| code.expires_at > now);
        let code = random_code(CODE_LEN);
        let expires_at = now + PAIRING_CODE_TTL_SECS;
        codes.codes.push(StoredCode { hash: hash(&code), expires_at, scopes: normalize_scopes(scopes) });
        self.write(CODES_FILE, &codes)?;
        Ok((format!("{}-{}", &code[..CODE_LEN / 2], &code[CODE_LEN / 2..]), expires_at))
    }

    /// Use up `code` and make a device credential for `name`. With
    /// `require_approval`, it works only once approved.
    pub fn pair(&self, code: &str, name: &str, require_approval: bool) -> Result<Paired, PairError> {
        {
            let mut failures = self.failures.lock().unwrap_or_else(|e| e.into_inner());
            failures.retain(|at| at.elapsed() < FAILURE_WINDOW);
            if failures.len() >= MAX_FAILURES {
                return Err(PairError::TooManyAttempts);
            }
        }
        let io = |e: io::Error| PairError::Io(e.to_string());
        let _lock = self.lock().map_err(io)?;
        let mut codes: Codes = self.read(CODES_FILE).map_err(io)?;
        let now = now();
        codes.codes.retain(|code| code.expires_at > now);
        let wanted = hash(&normalize_code(code));
        let found = codes.codes.iter().position(|stored| same(&stored.hash, &wanted));
        let Some(found) = found else {
            self.failures.lock().unwrap_or_else(|e| e.into_inner()).push(Instant::now());
            self.write(CODES_FILE, &codes).map_err(io)?;
            return Err(PairError::Invalid);
        };
        let used = codes.codes.remove(found);
        self.write(CODES_FILE, &codes).map_err(io)?;
        let approval_code = require_approval.then(|| random_code(APPROVAL_LEN));
        let approval = approval_code.as_ref().map(|code| StoredCode {
            hash: hash(code),
            expires_at: now + APPROVAL_TTL_SECS,
            scopes: Vec::new(),
        });
        let (device, token) = self.add_device(name, used.scopes, approval).map_err(io)?;
        let approval_code = approval_code.map(|code| format!("{}-{}", &code[..APPROVAL_LEN / 2], &code[APPROVAL_LEN / 2..]));
        Ok(Paired { device, token, approval_code })
    }

    /// Make a credential for `name` directly, as for a script. Its token is shown once.
    pub fn issue_session(&self, name: &str, scopes: &[Scope]) -> io::Result<(Device, String)> {
        let _lock = self.lock()?;
        self.add_device(name, normalize_scopes(scopes), None)
    }

    /// Store a new device; the caller holds the lock.
    fn add_device(&self, name: &str, scopes: Vec<Scope>, approval: Option<StoredCode>) -> io::Result<(Device, String)> {
        let mut devices: Devices = self.read(DEVICES_FILE)?;
        let now = now();
        devices.devices.retain(|d| !d.lapsed(now));
        let id = random_hex::<6>();
        let secret = random_hex::<32>();
        let name = name.trim();
        let name = if name.is_empty() { "Unnamed device" } else { name };
        let device = Device {
            id: id.clone(),
            name: name.chars().take(80).collect(),
            paired_at: now,
            last_seen: now,
            scopes,
            pending: approval.is_some(),
        };
        devices.devices.push(StoredDevice { device: device.clone(), secret_hash: hash(&secret), approval });
        self.write(DEVICES_FILE, &devices)?;
        Ok((device, format!("{TOKEN_PREFIX}{id}_{secret}")))
    }

    /// Let the device showing `code` in. Returns it, or `None` when no device
    /// waits with that code.
    pub fn approve(&self, code: &str) -> io::Result<Option<Device>> {
        let _lock = self.lock()?;
        let mut devices: Devices = self.read(DEVICES_FILE)?;
        let now = now();
        devices.devices.retain(|d| !d.lapsed(now));
        let wanted = hash(&normalize_code(code));
        let Some(found) = devices.devices.iter_mut()
            .find(|d| d.approval.as_ref().is_some_and(|a| same(&a.hash, &wanted)))
        else {
            return Ok(None);
        };
        found.approval = None;
        found.device.pending = false;
        found.device.last_seen = now;
        let device = found.device.clone();
        self.write(DEVICES_FILE, &devices)?;
        Ok(Some(device))
    }

    /// The devices with working or waiting credentials.
    pub fn devices(&self) -> io::Result<Vec<Device>> {
        let _lock = self.lock()?;
        let mut devices: Devices = self.read(DEVICES_FILE)?;
        let before = devices.devices.len();
        let now = now();
        devices.devices.retain(|d| !d.lapsed(now));
        if devices.devices.len() != before {
            self.write(DEVICES_FILE, &devices)?;
        }
        Ok(devices.devices.into_iter().map(|d| d.device).collect())
    }

    /// Remove device `id`; false when there is none.
    pub fn revoke(&self, id: &str) -> io::Result<bool> {
        let _lock = self.lock()?;
        let mut devices: Devices = self.read(DEVICES_FILE)?;
        let before = devices.devices.len();
        devices.devices.retain(|d| d.device.id != id);
        if devices.devices.len() == before {
            return Ok(false);
        }
        self.write(DEVICES_FILE, &devices)?;
        Ok(true)
    }

    /// The device a bearer token belongs to, if its credential works.
    pub fn authenticate(&self, token: &str) -> Result<Device, Denied> {
        let (id, secret) = token.strip_prefix(TOKEN_PREFIX).and_then(|t| t.split_once('_')).ok_or(Denied::Unknown)?;
        let wanted = hash(secret);
        let now = now();
        let device = self.current().ok_or(Denied::Unknown)?.into_iter()
            .find(|d| d.device.id == id && same(&d.secret_hash, &wanted))
            .filter(|d| !d.lapsed(now))
            .ok_or(Denied::Unknown)?;
        if device.approval.is_some() {
            return Err(Denied::Pending);
        }
        if now.saturating_sub(device.device.last_seen) >= SEEN_EVERY {
            self.seen(id);
        }
        Ok(device.device)
    }

    /// The paired devices, read again only when the file changed.
    fn current(&self) -> Option<Vec<StoredDevice>> {
        let path = self.dir.join(DEVICES_FILE);
        let modified = match fs::metadata(&path) {
            Ok(meta) => meta.modified().ok()?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Some(Vec::new()),
            Err(_) => return None,
        };
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, devices)) = cache.as_ref() {
            if *at == modified {
                return Some(devices.clone());
            }
        }
        let _lock = self.lock().ok()?;
        let devices: Devices = self.read(DEVICES_FILE).ok()?;
        *cache = Some((modified, devices.devices.clone()));
        Some(devices.devices)
    }

    fn seen(&self, id: &str) {
        let Ok(_lock) = self.lock() else { return };
        let Ok(mut devices) = self.read::<Devices>(DEVICES_FILE) else { return };
        if let Some(device) = devices.devices.iter_mut().find(|d| d.device.id == id) {
            device.device.last_seen = now();
            if let Err(e) = self.write(DEVICES_FILE, &devices) {
                log::warn!("could not record when device {id} was last seen: {e}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_pairs_one_device_once() {
        let dir = tempfile::tempdir().unwrap();
        let auth = Auth::new(dir.path());
        let (code, _) = auth.issue_code(&[]).unwrap();
        let typed = code.to_lowercase().replace('-', " ");
        let paired = auth.pair(&typed, "Laptop", false).unwrap();
        assert_eq!(auth.authenticate(&paired.token).unwrap().id, paired.device.id);
        assert_eq!(paired.device.scopes, Scope::all());
        assert_eq!(auth.pair(&code, "Again", false).unwrap_err(), PairError::Invalid);
    }

    #[test]
    fn revoking_one_device_keeps_the_other() {
        let dir = tempfile::tempdir().unwrap();
        let auth = Auth::new(dir.path());
        let a = auth.pair(&auth.issue_code(&[]).unwrap().0, "A", false).unwrap();
        let (a, a_token) = (a.device, a.token);
        let b_token = auth.pair(&auth.issue_code(&[]).unwrap().0, "B", false).unwrap().token;
        // Another process, such as the command line, revokes it.
        assert!(Auth::new(dir.path()).revoke(&a.id).unwrap());
        assert_eq!(auth.authenticate(&a_token), Err(Denied::Unknown));
        assert!(auth.authenticate(&b_token).is_ok());
    }

    #[test]
    fn wrong_or_forged_tokens_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let auth = Auth::new(dir.path());
        let Paired { device, token, .. } = auth.pair(&auth.issue_code(&[]).unwrap().0, "A", false).unwrap();
        assert!(auth.authenticate(&format!("{token}x")).is_err());
        assert!(auth.authenticate(&format!("kiln_{}_{}", device.id, "0".repeat(64))).is_err());
        assert!(auth.authenticate("Bearer nonsense").is_err());
    }

    #[test]
    fn expired_codes_do_not_pair() {
        let dir = tempfile::tempdir().unwrap();
        let auth = Auth::new(dir.path());
        let (code, _) = auth.issue_code(&[]).unwrap();
        let mut codes: Codes = auth.read(CODES_FILE).unwrap();
        codes.codes[0].expires_at = now() - 1;
        auth.write(CODES_FILE, &codes).unwrap();
        assert_eq!(auth.pair(&code, "Late", false).unwrap_err(), PairError::Invalid);
    }

    #[test]
    fn guessing_pauses_pairing() {
        let dir = tempfile::tempdir().unwrap();
        let auth = Auth::new(dir.path());
        let (code, _) = auth.issue_code(&[]).unwrap();
        for _ in 0..MAX_FAILURES {
            assert_eq!(auth.pair("AAAAA-AAAAA", "Guess", false).unwrap_err(), PairError::Invalid);
        }
        assert_eq!(auth.pair(&code, "Real", false).unwrap_err(), PairError::TooManyAttempts);
    }

    #[test]
    fn codes_carry_scopes_to_the_device() {
        let dir = tempfile::tempdir().unwrap();
        let auth = Auth::new(dir.path());
        let (code, _) = auth.issue_code(&[Scope::ThreadsWrite, Scope::ThreadsRead, Scope::ThreadsRead]).unwrap();
        let paired = auth.pair(&code, "Phone", false).unwrap();
        assert_eq!(paired.device.scopes, [Scope::ThreadsRead, Scope::ThreadsWrite]);
        let (device, token) = auth.issue_session("Script", &[Scope::ThreadsRead]).unwrap();
        assert_eq!(auth.authenticate(&token).unwrap(), device);
        assert!(!device.can(Scope::ThreadsWrite));
    }

    #[test]
    fn a_device_waits_for_approval_by_its_code() {
        let dir = tempfile::tempdir().unwrap();
        let auth = Auth::new(dir.path());
        let paired = auth.pair(&auth.issue_code(&[]).unwrap().0, "Tablet", true).unwrap();
        let shown = paired.approval_code.unwrap();
        assert!(paired.device.pending);
        assert_eq!(auth.authenticate(&paired.token), Err(Denied::Pending));
        assert_eq!(auth.approve("WRONG1").unwrap(), None);
        let approved = auth.approve(&shown.to_lowercase()).unwrap().unwrap();
        assert!(!approved.pending);
        assert!(auth.authenticate(&paired.token).is_ok());
        assert_eq!(auth.approve(&shown).unwrap(), None);
    }

    #[test]
    fn unused_and_unapproved_credentials_lapse() {
        let dir = tempfile::tempdir().unwrap();
        let auth = Auth::new(dir.path());
        let idle = auth.pair(&auth.issue_code(&[]).unwrap().0, "Idle", false).unwrap();
        let waiting = auth.pair(&auth.issue_code(&[]).unwrap().0, "Waiting", true).unwrap();
        let mut devices: Devices = auth.read(DEVICES_FILE).unwrap();
        for device in &mut devices.devices {
            device.device.paired_at = 1;
            device.device.last_seen = now() - kiln_core::remote::SESSION_IDLE_SECS - 1;
            if let Some(approval) = &mut device.approval {
                approval.expires_at = now() - 1;
            }
        }
        auth.write(DEVICES_FILE, &devices).unwrap();
        assert_eq!(auth.authenticate(&idle.token), Err(Denied::Unknown));
        assert_eq!(auth.authenticate(&waiting.token), Err(Denied::Unknown));
        assert!(auth.approve(&waiting.approval_code.unwrap()).unwrap().is_none());
        assert!(auth.devices().unwrap().is_empty());
    }
}
