//! The `kiln-server` command line.

use crate::api::{self, Api};
use crate::auth::Auth;
use crate::config::{self, Config};
use crate::host::{Host, Options};
use crate::network::{self, Plan};
use crate::tailscale::{self, Node};
use crate::{pairing, secrets, service, tls, visualize};
use kiln_core::remote::{Device, Scope, ServerInfo};
use kiln_core::Agent;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

const USAGE: &str = "\
Usage: kiln-server [--data-dir DIR] <command>

Setting up
  init [--name NAME] [--port PORT] [--listen ADDR] [--lan] [--tailscale]
       [--route URL]... [--host HOST]...
                         Make the data folder, its configuration and a certificate
  service install        Run the server at boot as a systemd user service
  service status|restart|uninstall
  service protect [--undo] [--yes]
                         Shield the server from the out-of-memory killer
  browser setup [--yes]  Check and prepare this host for preview rendering
  doctor [--fix|--dry-run]
                         Check the setup, and repair what can be repaired

Running
  serve [--lan] [--tailscale]
                         Run the server in the foreground (the default)
  status [--json]        Show how devices reach this server
  update [VERSION] [--channel stable|prerelease] [--allow-downgrade] [--yes]
                         Install another release, checked against its signature
  version                Print the version

Devices
  pair [--scope SCOPE]... [--no-qr]
                         Print a single-use pairing code, link and QR code
  auth pairing create    The same as pair
  auth approve CODE      Let in a new device that shows CODE
  auth session list [--json]
  auth session issue --name NAME [--scope SCOPE]...
                         Make a credential directly, as for a script
  auth session revoke ID Remove a device's access

Secrets
  secrets check          Check service.env and its 1Password references

Scopes: threads:read threads:write projects:write commands:run secrets:write
devices:manage. A device gets every scope unless --scope limits it.

The data folder is --data-dir, else $KILN_SERVER_DIR, else systemd's
$STATE_DIRECTORY, else ~/.local/state/kiln-server.";

/// Arguments still to be read.
struct Args(Vec<String>);

impl Args {
    fn flag(&mut self, name: &str) -> bool {
        let before = self.0.len();
        self.0.retain(|a| a != name);
        self.0.len() != before
    }

    fn values(&mut self, name: &str) -> Result<Vec<String>, String> {
        let mut values = Vec::new();
        while let Some(i) = self.0.iter().position(|a| a == name) {
            self.0.remove(i);
            if i >= self.0.len() {
                return Err(format!("{name} needs a value"));
            }
            values.push(self.0.remove(i));
        }
        Ok(values)
    }

    fn value(&mut self, name: &str) -> Result<Option<String>, String> {
        Ok(self.values(name)?.pop())
    }

    fn next(&mut self) -> Option<String> {
        (!self.0.is_empty()).then(|| self.0.remove(0))
    }

    fn done(&self) -> Result<(), String> {
        match self.0.first() {
            Some(extra) => Err(format!("Unexpected {extra:?}. `kiln-server help` lists the commands.")),
            None => Ok(()),
        }
    }

    fn scopes(&mut self) -> Result<Vec<Scope>, String> {
        self.values("--scope")?
            .iter()
            .flat_map(|s| s.split(',').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect::<Vec<_>>())
            .map(|name| Scope::parse(&name).ok_or_else(|| format!("{name:?} is not a scope. Scopes: {}.", scope_names())))
            .collect()
    }
}

fn scope_names() -> String {
    Scope::ALL.iter().map(|s| s.name()).collect::<Vec<_>>().join(", ")
}

pub fn run(args: Vec<String>) -> Result<(), String> {
    let mut args = Args(args);
    let data_flag = args.value("--data-dir")?.map(PathBuf::from);
    let command = args.next().unwrap_or_else(|| "serve".into());
    // `kiln-server update --help` asks for help, not for a release named --help.
    let help = args.0.iter().any(|a| a == "--help" || a == "-h");
    match command.as_str() {
        _ if help => {
            println!("{USAGE}");
            return Ok(());
        }
        "help" | "--help" | "-h" => {
            println!("{USAGE}");
            return Ok(());
        }
        "version" | "--version" | "-V" => {
            println!("kiln-server {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        "update" => return update(args),
        _ => {}
    }
    let data = config::data_dir(data_flag)?;
    let data = std::path::absolute(&data).unwrap_or(data);
    match command.as_str() {
        "init" => init(&data, args),
        "serve" => serve(&data, args),
        "status" => {
            let json = args.flag("--json");
            args.done()?;
            status(&data, json)
        }
        "doctor" | "check" => {
            let fix = args.flag("--fix");
            let dry_run = args.flag("--dry-run") || command == "check";
            args.done()?;
            crate::doctor::run(&data, fix, dry_run)
        }
        "pair" => pair(&data, args),
        "auth" => auth(&data, args),
        "service" => {
            let sub = args.next().unwrap_or_else(|| "status".into());
            match sub.as_str() {
                "install" => args.done().and_then(|()| service::install(&data)),
                "status" => args.done().and_then(|()| service::status()),
                "restart" => args.done().and_then(|()| service::restart()),
                "uninstall" => args.done().and_then(|()| service::uninstall()),
                "protect" => {
                    let undo = args.flag("--undo");
                    let yes = args.flag("--yes");
                    args.done()?;
                    service::protect(undo, yes)
                }
                other => Err(format!("Unknown service command {other:?}: install, status, restart, uninstall or protect.")),
            }
        }
        "browser" => match args.next().as_deref() {
            Some("setup") => {
                let yes = args.flag("--yes");
                args.done()?;
                let config = Config::load(&data)?;
                visualize::setup(config.preview_browser.as_deref(), config.browser_sandbox, &data.join("tmp"), yes)
            }
            _ => Err("Use `kiln-server browser setup`.".into()),
        },
        "secrets" => match args.next().as_deref() {
            Some("check") => {
                args.done()?;
                let config = Config::load(&data)?;
                if check_secrets(&data, &config) { Ok(()) } else { Err("Some settings did not resolve.".into()) }
            }
            _ => Err("Use `kiln-server secrets check`.".into()),
        },
        other => Err(format!("Unknown command {other:?}.\n\n{USAGE}")),
    }
}

fn hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .or_else(|_| std::fs::read_to_string("/etc/hostname"))
        .map(|name| name.trim().to_string())
        .ok()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "localhost".into())
}

fn init(data: &Path, mut args: Args) -> Result<(), String> {
    let name = args.value("--name")?;
    let port = args.value("--port")?;
    let listen = args.value("--listen")?;
    let lan = args.flag("--lan");
    let tailscale = args.flag("--tailscale");
    let routes = args.values("--route")?;
    let mut hosts = args.values("--host")?;
    args.done()?;
    let path = data.join(config::CONFIG_FILE);
    if path.exists() {
        return Err(format!("{} already exists. Edit it, or remove it to start over.", path.display()));
    }
    let port: u16 = match port {
        Some(port) => port.parse().map_err(|_| format!("{port:?} is not a port"))?,
        None => config::DEFAULT_PORT,
    };
    let listen: std::net::SocketAddr = match listen {
        Some(addr) => addr.parse().map_err(|_| format!("{addr:?} is not an address and port, such as 10.8.0.1:7443"))?,
        None => ([127, 0, 0, 1], port).into(),
    };
    let mut config = Config::new(name.unwrap_or_else(hostname), listen);
    config.lan = lan;
    config.tailscale = tailscale;
    config.routes = routes;
    for route in &config.routes {
        if !route.starts_with("https://") {
            return Err(format!("The route {route:?} must be an https:// address."));
        }
    }
    config::create_private_dir(data).map_err(|e| format!("Could not make {}: {e}", data.display()))?;
    // The certificate names what clients may connect to; they also pin it by fingerprint.
    hosts.push(hostname());
    if lan {
        hosts.extend(network::lan_addresses().iter().map(|ip| ip.to_string()));
    }
    if !listen.ip().is_unspecified() {
        hosts.push(listen.ip().to_string());
    }
    hosts.extend(["localhost".to_string(), "127.0.0.1".to_string()]);
    let mut sans = Vec::new();
    for host in hosts {
        if !sans.contains(&host) {
            sans.push(host);
        }
    }
    let (cert, key) = tls::self_signed(&sans)?;
    let write = |path: PathBuf, contents: &str| {
        config::write_private(&path, contents.as_bytes()).map_err(|e| format!("Could not write {}: {e}", path.display()))
    };
    write(config.cert_path(data), &cert)?;
    write(config.key_path(data), &key)?;
    write(path.clone(), &config.render())?;
    let fingerprint = tls::fingerprint(&tls::load_chain(&config.cert_path(data))?[0]);
    println!("Made {}", path.display());
    println!("Made a certificate for {}", sans.join(", "));
    println!("  SHA-256 fingerprint {fingerprint}");
    if !lan && !tailscale && !network::reaches_others(&listen) {
        println!("\nThe server listens on this machine only. Pass --lan or --tailscale, or edit config.toml, to reach it from other devices.");
    }
    println!("\nNext: `kiln-server doctor`, then `kiln-server service install` to run it at boot, then `kiln-server pair`.");
    Ok(())
}

fn agents() -> Vec<Agent> {
    Agent::ALL.into_iter().filter(|&agent| kiln_agent::providers::detect(agent).is_some()).collect()
}

/// The routes as things stand now, for the command line. The running server
/// works them out the same way when it starts.
pub fn current_plan(data: &Path, config: &Config) -> (Plan, Option<Result<Node, String>>) {
    let node = config.tailscale.then(tailscale::node);
    let trusted = node.as_ref().is_some_and(|n| n.as_ref().is_ok_and(|n| n.can_issue))
        && data.join("tls/tailscale.crt").exists();
    let plan = network::plan(config, &network::lan_addresses(), node.as_ref().and_then(|n| n.as_ref().ok()), trusted);
    (plan, node)
}

fn info(config: &Config, plan: &Plan, fingerprint: String) -> ServerInfo {
    ServerInfo { name: config.name.clone(), version: env!("CARGO_PKG_VERSION").into(), routes: plan.routes.clone(), fingerprint }
}

fn fingerprint(data: &Path, config: &Config) -> Result<String, String> {
    Ok(tls::fingerprint(&tls::load_chain(&config.cert_path(data))?[0]))
}

/// Wait a while for Tailscale, which may start after the server at boot.
fn wait_for_tailscale() -> Result<Node, String> {
    let started = Instant::now();
    loop {
        match tailscale::node() {
            Ok(node) => return Ok(node),
            Err(e) if started.elapsed() > Duration::from_secs(60) => return Err(e),
            Err(e) => {
                if started.elapsed() < Duration::from_secs(1) {
                    log::info!("waiting for Tailscale: {e}");
                }
                std::thread::sleep(Duration::from_secs(2));
            }
        }
    }
}

/// Get Tailscale's certificate for `node` and serve it to clients that ask for its name.
fn tailscale_cert(data: &Path, node: &Node, certs: &tls::Certs) -> Result<(), String> {
    let (cert, key) = tailscale::cert(node, &data.join("tls"))?;
    certs.set_named(&node.name, tls::certified_key(&cert, &key)?);
    Ok(())
}

fn serve(data: &Path, mut args: Args) -> Result<(), String> {
    let lan = args.flag("--lan");
    let use_tailscale = args.flag("--tailscale");
    args.done()?;
    service::refuse_root()?;
    let signals = block_signals()?;
    let mut config = Config::load(data)?;
    let lock = std::fs::OpenOptions::new().write(true).create(true).truncate(false)
        .open(data.join("server.lock"))
        .map_err(|e| format!("Could not open the server lock: {e}"))?;
    lock.try_lock().map_err(|e| format!("Could not lock {} for serving: {e}", data.display()))?;
    config.lan |= lan;
    config.tailscale |= use_tailscale;
    // Before any thread starts: the environment is the agents' too.
    for problem in secrets::apply_env(data, config.secrets.op_account.as_deref())? {
        log::warn!("service.env: {problem}");
    }
    if let Some(score) = service::own_oom_score().filter(|score| *score < 0) {
        log::info!("shielded from the OOM killer (score {score}); agents and commands start at 0");
        #[cfg(target_os = "linux")]
        kiln_agent::process::set_child_oom_score_adj(0);
    }
    let certs = tls::Certs::load(&config.cert_path(data), &config.key_path(data))?;
    let mut node = None;
    let mut trusted = false;
    if config.tailscale {
        match wait_for_tailscale() {
            Ok(found) => {
                match tailscale_cert(data, &found, &certs) {
                    Ok(()) => trusted = true,
                    Err(e) => log::warn!("Tailscale route uses the server's own certificate: {e}"),
                }
                node = Some(found);
            }
            Err(e) => log::warn!("no Tailscale route: {e}"),
        }
    }
    let plan = network::plan(&config, &network::lan_addresses(), node.as_ref(), trusted);
    let found = agents();
    if found.is_empty() {
        log::warn!("no agent command line tool is on PATH; turns will fail until one is installed");
    }
    let browser = visualize::find(config.preview_browser.as_deref())
        .map(|path| visualize::Browser { path, sandbox: config.browser_sandbox });
    match &browser {
        Some(browser) => log::info!(
            "rendering visualization previews with {}{}",
            browser.path.display(),
            if browser.sandbox { "" } else { " (sandbox off)" }
        ),
        None => log::info!("no Chromium found; visualization previews are not rendered"),
    }
    let options = Options { resume_after_restart: config.resume_after_restart, secrets: config.secrets.clone() };
    let (first, more) = plan.listen.split_first().ok_or("Nothing to listen on.")?;
    let listener = api::bind(*first)?;
    let host = Host::open(data, info(&config, &plan, certs.fingerprint.clone()), found, browser, options)?;
    let api = Arc::new(Api {
        host: host.clone(),
        auth: Auth::new(data),
        tls: tls::server_config(certs.clone())?,
        fingerprint: certs.fingerprint.clone(),
        require_approval: config.require_approval,
    });
    log::info!("Kiln Server {} listening on {first} (certificate SHA-256 {})", env!("CARGO_PKG_VERSION"), certs.fingerprint);
    {
        let api = api.clone();
        std::thread::spawn(move || api.serve(listener));
    }
    for addr in more.iter().copied() {
        let api = api.clone();
        // An address that is not up yet, such as Tailscale's IPv6 one, must not hold the others up.
        std::thread::spawn(move || match api::bind(addr) {
            Ok(listener) => {
                log::info!("listening on {addr}");
                api.serve(listener);
            }
            Err(e) => log::warn!("{e}"),
        });
    }
    for route in &plan.routes {
        log::info!("route {}: {}{}", route.kind.label(), route.url, if route.trusted { " (trusted certificate)" } else { "" });
    }
    if let Some(node) = node.filter(|_| trusted) {
        let data = data.to_path_buf();
        std::thread::spawn(move || loop {
            std::thread::sleep(tailscale::RENEW_EVERY);
            if let Err(e) = tailscale_cert(&data, &node, &certs) {
                log::warn!("could not renew the Tailscale certificate: {e}");
            }
        });
    }
    let signal = wait_for(&signals);
    log::info!("received {signal}; stopping running agents and saving");
    host.shut_down();
    log::info!("stopped");
    Ok(())
}

/// Hold back SIGTERM and SIGINT in every thread, so one thread can wait for them.
fn block_signals() -> Result<libc::sigset_t, String> {
    // SAFETY: the set is initialized by sigemptyset before use, and the
    // mask is set before any other thread starts.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGTERM);
        libc::sigaddset(&mut set, libc::SIGINT);
        if libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut()) != 0 {
            return Err("Could not set up signal handling.".into());
        }
        Ok(set)
    }
}

fn wait_for(set: &libc::sigset_t) -> &'static str {
    let mut signal = 0;
    // SAFETY: the set was initialized by block_signals.
    unsafe { libc::sigwait(set, &mut signal) };
    if signal == libc::SIGINT { "SIGINT" } else { "SIGTERM" }
}

fn status(data: &Path, json: bool) -> Result<(), String> {
    let config = Config::load(data)?;
    let fingerprint = fingerprint(data, &config)?;
    let (plan, node) = current_plan(data, &config);
    let service = service::state();
    let devices = Auth::new(data).devices().map_err(|e| e.to_string())?;
    let pending = devices.iter().filter(|d| d.pending).count();
    if json {
        let value = serde_json::json!({
            "name": config.name,
            "version": env!("CARGO_PKG_VERSION"),
            "fingerprint": fingerprint,
            "routes": plan.routes,
            "listen": plan.listen,
            "tailscale": node.as_ref().map(|n| match n {
                Ok(n) => serde_json::json!({ "name": n.name, "certificates": n.can_issue }),
                Err(e) => serde_json::json!({ "error": e }),
            }),
            "service": service,
            "devices": { "paired": devices.len() - pending, "waiting": pending },
        });
        println!("{}", serde_json::to_string_pretty(&value).unwrap_or_default());
        return Ok(());
    }
    println!("Kiln Server  {} ({})", config.name, env!("CARGO_PKG_VERSION"));
    println!("Certificate  SHA-256 {fingerprint}");
    println!("Listens on   {}", plan.listen.iter().map(|a| a.to_string()).collect::<Vec<_>>().join(", "));
    println!("Routes, in the order clients try them:");
    for route in &plan.routes {
        let trust = if route.trusted { "  trusted certificate" } else { "" };
        println!("  {:<13}{}{trust}", route.kind.label(), route.url);
    }
    if let Some(Err(e)) = &node {
        println!("  Tailscale    unavailable: {e}");
    }
    if plan.routes.iter().all(|r| r.kind == kiln_core::remote::RouteKind::Local) {
        println!("  Only this machine reaches the server. Set `lan` or `tailscale` in config.toml.");
    }
    println!("Devices      {} paired{}", devices.len() - pending,
        if pending > 0 { format!(", {pending} waiting for approval") } else { String::new() });
    if service.installed {
        println!("Service      {}", service.state);
    } else {
        println!("Service      not installed");
    }
    Ok(())
}

fn pair(data: &Path, mut args: Args) -> Result<(), String> {
    let scopes = args.scopes()?;
    let no_qr = args.flag("--no-qr");
    args.done()?;
    let config = Config::load(data)?;
    let fingerprint = fingerprint(data, &config)?;
    let (plan, _) = current_plan(data, &config);
    let (code, _) = Auth::new(data).issue_code(&scopes).map_err(|e| format!("Could not save the pairing code: {e}"))?;
    let info = info(&config, &plan, fingerprint.clone());
    let link = pairing::link(&info, &code);
    if !no_qr {
        if let Some(qr) = pairing::qr(&link) {
            println!("{qr}");
        }
    }
    println!("Pairing code  {code}");
    println!("Works once, for the next {} minutes. Treat the code and link like a password.", kiln_core::remote::PAIRING_CODE_TTL_SECS / 60);
    println!("Link          {link}");
    for route in &plan.routes {
        println!("Route         {:<13}{}", route.kind.label(), route.url);
    }
    println!("Certificate   SHA-256 {fingerprint}");
    let scopes = if scopes.is_empty() { "all".to_string() } else { scopes.iter().map(|s| s.name()).collect::<Vec<_>>().join(", ") };
    println!("Scopes        {scopes}");
    if config.require_approval {
        println!("\nThe new device then shows an approval code: let it in with `kiln-server auth approve CODE`.");
    }
    Ok(())
}

fn auth(data: &Path, mut args: Args) -> Result<(), String> {
    let auth = Auth::new(data);
    match (args.next().as_deref(), args.next().as_deref()) {
        (Some("pairing"), Some("create")) => pair(data, args),
        (Some("approve"), Some(code)) => {
            args.done()?;
            match auth.approve(code).map_err(|e| e.to_string())? {
                Some(device) => {
                    println!("Approved {} ({}).", device.name, device.id);
                    Ok(())
                }
                None => Err("No device waits with that code. Codes work for 10 minutes; pair the device again if it ran out.".into()),
            }
        }
        (Some("session"), Some("list")) => {
            let json = args.flag("--json");
            args.done()?;
            let devices = auth.devices().map_err(|e| e.to_string())?;
            if json {
                println!("{}", serde_json::to_string_pretty(&devices).unwrap_or_default());
            } else if devices.is_empty() {
                println!("No paired devices. `kiln-server pair` makes a code for one.");
            } else {
                for device in devices {
                    print_device(&device);
                }
            }
            Ok(())
        }
        (Some("session"), Some("issue")) => {
            let name = args.value("--name")?.ok_or("Name the credential with --name.")?;
            let scopes = args.scopes()?;
            args.done()?;
            let (device, token) = auth.issue_session(&name, &scopes).map_err(|e| e.to_string())?;
            print_device(&device);
            println!("Token (shown once): {token}");
            println!("Send it as `Authorization: Bearer <token>`. It lapses after 30 days unused.");
            Ok(())
        }
        (Some("session"), Some("revoke")) => {
            let id = args.next().ok_or("Which session? `kiln-server auth session list` lists them.")?;
            args.done()?;
            if auth.revoke(&id).map_err(|e| e.to_string())? {
                println!("Revoked {id}. Its next request is refused; running work continues.");
                Ok(())
            } else {
                Err(format!("There is no session {id}. `kiln-server auth session list` lists them."))
            }
        }
        _ => Err("Use `auth pairing create`, `auth approve CODE`, or `auth session list|issue|revoke`.".into()),
    }
}

fn print_device(device: &Device) {
    let state = if device.pending { "  waiting for approval".to_string() } else { format!("  last used {}", ago(device.last_seen)) };
    let scopes = if device.scopes == Scope::all() {
        "all scopes".to_string()
    } else {
        device.scopes.iter().map(|s| s.name()).collect::<Vec<_>>().join(", ")
    };
    println!("{}  {}  paired {}{state}  {scopes}", device.id, device.name, ago(device.paired_at));
}

fn ago(at: u64) -> String {
    if at == 0 {
        return "never".into();
    }
    let secs = crate::auth::now().saturating_sub(at);
    match secs {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", secs / 60),
        3600..86400 => format!("{} h ago", secs / 3600),
        _ => format!("{} days ago", secs / 86400),
    }
}

/// Print each setting of service.env and whether it resolves. Values are never shown.
pub fn check_secrets(data: &Path, config: &Config) -> bool {
    let path = data.join(secrets::SERVICE_ENV);
    let settings = match secrets::read_env(&path) {
        Ok(settings) => settings,
        Err(e) => {
            println!("service.env  {e}");
            return false;
        }
    };
    if settings.is_empty() {
        println!("service.env  no settings ({})", path.display());
        return true;
    }
    let mut ok = true;
    for setting in &settings {
        if setting.is_reference() {
            match secrets::read_reference_with_env(&setting.value, config.secrets.op_account.as_deref(), &settings) {
                Ok(_) => println!("service.env  {} from 1Password: ok", setting.name),
                Err(e) => {
                    ok = false;
                    println!("service.env  {}: {e}", setting.name);
                }
            }
        } else {
            println!("service.env  {} set", setting.name);
        }
    }
    ok
}

fn update(mut args: Args) -> Result<(), String> {
    let channel = args.value("--channel")?;
    let allow_downgrade = args.flag("--allow-downgrade");
    let yes = args.flag("--yes");
    let version = args.next();
    args.done()?;
    let prerelease = match channel.as_deref() {
        None => None,
        Some("stable") => Some(false),
        Some("prerelease" | "pre-release" | "nightly" | "alpha" | "beta") => Some(true),
        Some(other) => return Err(format!("{other:?} is not a channel: use stable or prerelease.")),
    };
    let version = version
        .map(|v| semver::Version::parse(v.trim_start_matches('v')).map_err(|_| format!("{v:?} is not a version, such as 0.2.0")))
        .transpose()?;
    crate::update::run(crate::update::Options { version, prerelease, allow_downgrade, yes })
}
