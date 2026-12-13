//! Where the server keeps its data, and its configuration file.

use serde::{Deserialize, Serialize};
use kiln_core::remote::RouteKind;
use std::fs;
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

pub const CONFIG_FILE: &str = "config.toml";
pub const DEFAULT_PORT: u16 = 7443;

/// The data folder: `--data-dir`, then `KILN_SERVER_DIR`, then systemd's
/// `STATE_DIRECTORY`, then `$XDG_STATE_HOME/kiln-server` or
/// `~/.local/state/kiln-server`.
pub fn data_dir(flag: Option<PathBuf>) -> Result<PathBuf, String> {
    let var = |name| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    if let Some(dir) = flag.or_else(|| var("KILN_SERVER_DIR")) {
        return Ok(dir);
    }
    // systemd may list several, separated by colons; the first is ours.
    if let Some(dirs) = std::env::var_os("STATE_DIRECTORY").filter(|v| !v.is_empty()) {
        if let Some(first) = std::env::split_paths(&dirs).next() {
            return Ok(first);
        }
    }
    if let Some(state) = var("XDG_STATE_HOME") {
        return Ok(state.join("kiln-server"));
    }
    var("HOME")
        .map(|home| home.join(".local/state/kiln-server"))
        .ok_or_else(|| "Could not choose a data folder: set KILN_SERVER_DIR or pass --data-dir.".into())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// What the server calls itself to clients.
    pub name: String,
    /// The address and port to listen on. This machine only by default.
    pub listen: SocketAddr,
    /// Listen on every network the machine is on, and offer its local addresses as routes.
    #[serde(default)]
    pub lan: bool,
    /// Listen on the machine's Tailscale addresses too, with a certificate from Tailscale.
    #[serde(default)]
    pub tailscale: bool,
    /// More addresses clients may use, most preferred first: a VPN address,
    /// a tunnel, or a public name, such as `https://kiln.example.com`.
    #[serde(default)]
    pub routes: Vec<String>,
    /// Preferred route kinds. Kinds omitted here keep their default relative order.
    #[serde(default)]
    pub route_order: Vec<RouteKind>,
    #[serde(default, rename = "url", skip_serializing)]
    legacy_url: Option<String>,
    /// A newly paired device waits until someone approves it here or on a paired device.
    #[serde(default)]
    pub require_approval: bool,
    /// Continue turns a restart cut short, unless they waited for the user.
    #[serde(default = "yes")]
    pub resume_after_restart: bool,
    /// Chromium or Chrome for rendering visualization previews; found on PATH when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_browser: Option<PathBuf>,
    /// Run the preview browser in its sandbox. Turn off only where the host
    /// cannot give it one, such as some containers.
    #[serde(default = "yes")]
    pub browser_sandbox: bool,
    #[serde(default)]
    pub secrets: Secrets,
    pub tls: Tls,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Secrets {
    /// The 1Password account `op` uses, when it is signed in to several.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub op_account: Option<String>,
    /// 1Password references a device may answer an agent's secret request
    /// with, such as `op://Dev/Stripe/test key`. A reference ending in `/`
    /// allows everything under it.
    #[serde(default)]
    pub references: Vec<String>,
}

impl Secrets {
    pub fn allows(&self, reference: &str) -> bool {
        self.references.iter().any(|allowed| {
            if allowed.ends_with('/') { reference.starts_with(allowed.as_str()) } else { reference == allowed }
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tls {
    /// PEM certificate chain, leaf first. Relative paths are inside the data folder.
    pub cert: PathBuf,
    /// PEM private key.
    pub key: PathBuf,
}

impl Config {
    pub fn new(name: String, listen: SocketAddr) -> Self {
        Self {
            name,
            listen,
            lan: false,
            tailscale: false,
            routes: Vec::new(),
            route_order: Vec::new(),
            legacy_url: None,
            require_approval: false,
            resume_after_restart: true,
            preview_browser: None,
            browser_sandbox: true,
            secrets: Secrets::default(),
            tls: Tls { cert: "tls/cert.pem".into(), key: "tls/key.pem".into() },
        }
    }

    pub fn load(data: &Path) -> Result<Self, String> {
        let path = data.join(CONFIG_FILE);
        let text = fs::read_to_string(&path).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => format!(
                "There is no configuration at {}. Run `kiln-server init` first, with the same data folder.",
                path.display()
            ),
            _ => format!("Could not read {}: {e}", path.display()),
        })?;
        let mut config: Self = toml::from_str(&text).map_err(|e| format!("{} is not valid: {e}", path.display()))?;
        if let Some(url) = config.legacy_url.take().filter(|url| !config.routes.contains(url)) {
            config.routes.push(url);
        }
        for route in &config.routes {
            if !route.starts_with("https://") {
                return Err(format!("{}: the route {route:?} must be an https:// address.", path.display()));
            }
        }
        Ok(config)
    }

    pub fn cert_path(&self, data: &Path) -> PathBuf {
        data.join(&self.tls.cert)
    }

    pub fn key_path(&self, data: &Path) -> PathBuf {
        data.join(&self.tls.key)
    }

    /// The file `init` writes, with comments explaining each setting.
    pub fn render(&self) -> String {
        let quote = |s: &str| toml_string(s);
        let list = |items: &[String]| format!("[{}]", items.iter().map(|s| quote(s)).collect::<Vec<_>>().join(", "));
        let route_order = serde_json::to_string(&self.route_order).expect("route kinds serialize as strings");
        let browser = match &self.preview_browser {
            Some(path) => format!("preview_browser = {}", quote(&path.to_string_lossy())),
            None => "# preview_browser = \"/usr/bin/chromium\"".into(),
        };
        let account = match &self.secrets.op_account {
            Some(account) => format!("op_account = {}", quote(account)),
            None => "# op_account = \"my.1password.com\"".into(),
        };
        format!(
            "# Kiln Server configuration. Restart the server after changing it\n\
             # (`kiln-server service restart`).\n\
             \n\
             # How the server names itself to the clients that connect.\n\
             name = {}\n\
             \n\
             # The address and port to listen on. 127.0.0.1 keeps the server to this\n\
             # machine; `lan` and `tailscale` open it to more.\n\
             listen = {}\n\
             \n\
             # Listen on every network this machine is on, and offer its local addresses to clients.\n\
             lan = {}\n\
             \n\
             # Listen on this machine's Tailscale addresses too, with a certificate from Tailscale\n\
             # for its tailnet name. Needs MagicDNS and HTTPS turned on for the tailnet.\n\
             tailscale = {}\n\
             \n\
             # More addresses clients may use, most preferred first: a VPN address, a tunnel or a\n\
             # public name that reaches this server.\n\
             routes = {}\n\
             # Optional preference by route kind: tailscale, lan, custom, local.\n\
             route_order = {route_order}\n\
             \n\
             # Newly paired devices wait until approved with `kiln-server auth approve CODE`.\n\
             require_approval = {}\n\
             \n\
             # After a restart, continue turns it cut short, unless they waited for an answer.\n\
             resume_after_restart = {}\n\
             \n\
             # Chromium or Chrome for visualization previews. Found on PATH when unset.\n\
             {browser}\n\
             # Turn off only where the host cannot sandbox Chromium; see `kiln-server browser setup`.\n\
             browser_sandbox = {}\n\
             \n\
             [secrets]\n\
             # The 1Password account `op` uses, when it is signed in to several.\n\
             {account}\n\
             # 1Password references a device may answer an agent's secret request with.\n\
             # One ending in / allows everything under it, such as \"op://Kiln/\".\n\
             references = {}\n\
             \n\
             [tls]\n\
             # PEM certificate chain and private key for every route but Tailscale's.\n\
             # Relative paths are inside the data folder.\n\
             cert = {}\n\
             key = {}\n",
            quote(&self.name),
            quote(&self.listen.to_string()),
            self.lan,
            self.tailscale,
            list(&self.routes),
            self.require_approval,
            self.resume_after_restart,
            self.browser_sandbox,
            list(&self.secrets.references),
            quote(&self.tls.cert.to_string_lossy()),
            quote(&self.tls.key.to_string_lossy()),
        )
    }
}

fn toml_string(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

/// Write `contents` to `path` so a crash leaves the old file or the new one,
/// readable only by the server's account.
pub fn write_private(path: &Path, contents: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let dir = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".{}.tmp", path.file_name().unwrap_or_default().to_string_lossy()));
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp)?;
    file.write_all(contents)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&tmp, path)
}

/// Make the data folder, readable only by the server's account.
pub fn create_private_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_legacy_url_is_kept_as_an_additional_route() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(CONFIG_FILE), r#"
            name = "box"
            listen = "127.0.0.1:7443"
            url = "https://box.example"
            [tls]
            cert = "tls/cert.pem"
            key = "tls/key.pem"
        "#).unwrap();
        let config = Config::load(dir.path()).unwrap();
        assert_eq!(config.routes, ["https://box.example"]);
    }

    #[test]
    fn rendered_config_loads_back() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config::new("box \"one\"".into(), "100.64.0.1:7443".parse().unwrap());
        config.tls.key = "/etc/kiln/key.pem".into();
        config.lan = true;
        config.routes = vec!["https://kiln.example.com".into()];
        config.secrets.references = vec!["op://Kiln/".into()];
        config.browser_sandbox = false;
        fs::write(dir.path().join(CONFIG_FILE), config.render()).unwrap();
        let loaded = Config::load(dir.path()).unwrap();
        assert_eq!(loaded.name, config.name);
        assert_eq!(loaded.listen, config.listen);
        assert!(loaded.lan && !loaded.tailscale && !loaded.browser_sandbox && loaded.resume_after_restart);
        assert_eq!(loaded.routes, config.routes);
        assert!(loaded.secrets.allows("op://Kiln/Stripe/key") && !loaded.secrets.allows("op://Private/x"));
        assert_eq!(loaded.cert_path(dir.path()), dir.path().join("tls/cert.pem"));
        assert_eq!(loaded.key_path(dir.path()), PathBuf::from("/etc/kiln/key.pem"));
    }

    #[test]
    fn a_missing_config_says_how_to_make_one() {
        let dir = tempfile::tempdir().unwrap();
        let error = Config::load(dir.path()).unwrap_err();
        assert!(error.contains("kiln-server init"), "{error}");
    }
}
