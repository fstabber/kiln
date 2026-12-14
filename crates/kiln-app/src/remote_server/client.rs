//! Direct HTTPS transport and the desktop's saved device credential.

use kiln_core::remote::{
    ApiError, EventBatch, PairRequest, PairResponse, Scope, Snapshot, ThreadDetail,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use ureq::http::{StatusCode, Uri};
use ureq::tls::{Certificate, RootCerts, TlsConfig};

pub(super) type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub(super) enum Error {
    Setup(String),
    Connection(ureq::Error),
    Server(StatusCode, Option<ApiError>),
}

impl Error {
    pub fn status(&self) -> Option<StatusCode> {
        match self {
            Self::Server(status, _) => Some(*status),
            _ => None,
        }
    }

    pub fn can_retry(&self) -> bool {
        matches!(self, Self::Connection(_))
            || self.status().is_some_and(|status| status.is_server_error())
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Setup(message) => out.write_str(message),
            Self::Connection(error) => write!(
                out,
                "HTTPS connection failed. Check the server address, network and certificate. {error}"
            ),
            Self::Server(_, Some(error)) => out.write_str(&error.message),
            Self::Server(status, None) => write!(out, "The server returned {status}."),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct SavedDevice {
    pub url: String,
    pub token: String,
    pub certificate: Option<Vec<u8>>,
    pub approval_code: Option<String>,
    pub server_name: String,
    pub scopes: Vec<Scope>,
}

pub(super) fn device_file() -> PathBuf {
    crate::persist::state_path().with_file_name("server-device.json")
}

impl SavedDevice {
    pub fn load(path: &Path) -> io::Result<Option<Self>> {
        match std::fs::read(path) {
            Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        let directory = path
            .parent()
            .ok_or_else(|| io::Error::other("No data directory"))?;
        std::fs::create_dir_all(directory)?;
        // NamedTempFile creates a private file and replaces the old credential atomically.
        let mut file = tempfile::NamedTempFile::new_in(directory)?;
        serde_json::to_writer(&mut file, self)?;
        file.flush()?;
        file.as_file().sync_all()?;
        file.persist(path)?;
        Ok(())
    }
}

#[derive(Clone)]
pub(super) struct Client {
    agent: ureq::Agent,
    pub url: String,
    token: String,
}

impl Client {
    fn new(url: &str, token: String, certificate: Option<&[u8]>) -> Result<Self> {
        let url = origin(url)?;
        let mut config = ureq::Agent::config_builder()
            .https_only(true)
            .proxy(None)
            .max_redirects(0)
            .timeout_connect(Some(Duration::from_secs(5)))
            .timeout_global(Some(Duration::from_secs(14)))
            .http_status_as_error(false);
        if let Some(der) = certificate {
            let tls = TlsConfig::builder()
                .root_certs(RootCerts::Specific(Arc::new(vec![Certificate::from_der(
                    der,
                )
                .to_owned()])))
                .build();
            config = config.tls_config(tls);
        }
        Ok(Self {
            agent: config.build().into(),
            url,
            token,
        })
    }

    pub fn from_saved(saved: &SavedDevice) -> Result<Self> {
        Self::new(
            &saved.url,
            saved.token.clone(),
            saved.certificate.as_deref(),
        )
    }

    pub fn pair(url: &str, code: String, certificate_path: Option<&Path>) -> Result<SavedDevice> {
        let certificate = certificate_path
            .map(|path| {
                let bytes = std::fs::read(path).map_err(|error| {
                    Error::Setup(format!("Could not read the server certificate. {error}"))
                })?;
                let certificate = Certificate::from_pem(&bytes).map_err(|_| {
                    Error::Setup("Choose the server's certificate PEM file.".into())
                })?;
                Ok(certificate.der().to_vec())
            })
            .transpose()?;
        let client = Self::new(url, String::new(), certificate.as_deref())?;
        let device_name = std::env::var("HOSTNAME")
            .or_else(|_| std::env::var("COMPUTERNAME"))
            .unwrap_or_else(|_| "Kiln desktop".into());
        let response: PairResponse = client.post("pair", &PairRequest { code, device_name })?;
        Ok(SavedDevice {
            url: client.url,
            token: response.token,
            certificate,
            approval_code: response.approval_code,
            server_name: response.server.name,
            scopes: response.device.scopes,
        })
    }

    pub fn snapshot(&self) -> Result<Snapshot> {
        self.get("state")
    }

    pub fn thread(&self, id: u64) -> Result<ThreadDetail> {
        self.get(&format!("threads/{id}"))
    }

    pub fn changes(&self, epoch: &str, seq: u64) -> Result<EventBatch> {
        let epoch =
            percent_encoding::utf8_percent_encode(epoch, percent_encoding::NON_ALPHANUMERIC);
        self.get(&format!("events?epoch={epoch}&after={seq}&wait=5"))
    }

    pub fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        self.decode(
            self.agent
                .get(format!("{}/v1/{path}", self.url))
                .header("Authorization", format!("Bearer {}", self.token))
                .call(),
        )
    }

    pub fn post<T: DeserializeOwned>(&self, path: &str, body: &impl Serialize) -> Result<T> {
        let mut request = self.agent.post(format!("{}/v1/{path}", self.url));
        if !self.token.is_empty() {
            request = request.header("Authorization", format!("Bearer {}", self.token));
        }
        self.decode(request.send_json(body))
    }

    fn decode<T: DeserializeOwned>(
        &self,
        response: std::result::Result<ureq::http::Response<ureq::Body>, ureq::Error>,
    ) -> Result<T> {
        let mut response = response.map_err(Error::Connection)?;
        let status = response.status();
        if !status.is_success() {
            return Err(Error::Server(status, response.body_mut().read_json().ok()));
        }
        if status == StatusCode::NO_CONTENT {
            return serde_json::from_value(serde_json::Value::Null)
                .map_err(|error| Error::Setup(error.to_string()));
        }
        response
            .body_mut()
            .with_config()
            .limit(64 << 20)
            .read_json()
            .map_err(Error::Connection)
    }
}

pub(super) fn origin(text: &str) -> Result<String> {
    let bad =
        || Error::Setup("Enter the server's HTTPS address, including its port if needed.".into());
    let uri = text.trim().parse::<Uri>().map_err(|_| bad())?;
    let authority = uri.authority().ok_or_else(bad)?;
    if uri.scheme_str() != Some("https")
        || authority.as_str().contains('@')
        || !uri.host().is_some_and(|host| !host.is_empty())
        || uri.path() != "/"
        || uri.query().is_some()
        || text.contains('#')
    {
        return Err(bad());
    }
    Ok(format!("https://{authority}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_direct_https_origins_are_accepted() {
        assert_eq!(
            origin(" https://localhost:7443/ ").unwrap(),
            "https://localhost:7443"
        );
        assert_eq!(origin("https://[::1]:7443").unwrap(), "https://[::1]:7443");
        for bad in [
            "http://localhost",
            "https://me@localhost",
            "https://localhost/v1",
            "https://localhost?x=y",
            "https://localhost/#fragment",
            "localhost",
        ] {
            assert!(origin(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_device_is_reloaded_from_its_own_file() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("device.json");
        assert!(SavedDevice::load(&path).unwrap().is_none());
        let device = SavedDevice {
            url: "https://kiln.invalid".into(),
            token: "test credential".into(),
            certificate: None,
            approval_code: None,
            server_name: "Test server".into(),
            scopes: Scope::all(),
        };
        device.save(&path).unwrap();
        assert_eq!(
            SavedDevice::load(&path).unwrap().unwrap().token,
            device.token
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }
}
