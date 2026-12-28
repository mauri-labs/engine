//! Install public, signed data. The trusted launch profile ships with the native binary.
mod catalog;
pub mod disk;

use reqwest::blocking::Client;
use serde::Deserialize;
use std::{
    io::Read,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        OnceLock,
    },
    time::Duration,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    id: String,
    key: [u8; 32],
    packages: Vec<String>,
    features: Vec<String>,
    base: String,
}

pub(crate) struct Source {
    profile: Profile,
    cache: PathBuf,
    session: OnceLock<Result<disk::Installed, String>>,
    cancelled: AtomicBool,
}

impl Source {
    pub(crate) fn new(root: &Path, save: &Path) -> Result<Self, String> {
        let bytes = std::fs::read(root.join("content.json")).map_err(|e| e.to_string())?;
        let profile: Profile = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        let cache = save
            .parent()
            .ok_or("Missing save directory")?
            .join("packages");
        let cache = disk::publisher_root(&cache,&profile.key);
        Ok(Self {
            profile,
            cache,
            session: OnceLock::new(),
            cancelled: AtomicBool::new(false),
        })
    }

    fn open(&self) -> Result<disk::Installed, String> {
        let p = &self.profile;
        let features = p.features.iter().map(String::as_str).collect::<Vec<_>>();
        let ids = p.packages.iter().map(String::as_str).collect::<Vec<_>>();
        if let Ok(installed) =
            disk::install(&self.cache, &p.id, &p.key, &features, &ids, None, |_, _| {
                Err("Network disabled".into())
            })
        {
            return Ok(installed);
        }
        let base = reqwest::Url::parse(&p.base).map_err(|e| e.to_string())?;
        let local = matches!(base.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
        if !(base.scheme() == "https" || (base.scheme() == "http" && local))
            || !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
            || !base.path().ends_with('/')
        {
            return Err("Expected HTTPS or loopback content directory".into());
        }
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| e.to_string())?;
        let get = |name: &str, limit: usize| -> Result<Vec<u8>, String> {
            if self.cancelled.load(Ordering::Acquire) {
                return Err("Installation cancelled".into());
            }
            let url = base.join(name).map_err(|e| e.to_string())?;
            let response = client.get(url).send().map_err(|e| e.to_string())?;
            if response.status() != 200
                || response.content_length().is_some_and(|n| n > limit as u64)
            {
                return Err(format!("Failed to fetch {name}"));
            }
            let mut bytes = Vec::new();
            response
                .take(limit as u64 + 1)
                .read_to_end(&mut bytes)
                .map_err(|e| e.to_string())?;
            if bytes.len() > limit {
                return Err("Oversized content".into());
            }
            if self.cancelled.load(Ordering::Acquire) {
                return Err("Installation cancelled".into());
            }
            Ok(bytes)
        };
        let catalog = get("catalog.json", 4 * 1024 * 1024)?;
        let signature = get("catalog.sig", 64)?;
        disk::install(
            &self.cache,
            &p.id,
            &p.key,
            &features,
            &ids,
            Some((&catalog, &signature)),
            |hash, n| get(&format!("blocks/{hash}"), n),
        )
    }

    pub(crate) fn read(&self, key: &str) -> Result<Vec<u8>, String> {
        self.session
            .get_or_init(|| self.open())
            .as_ref()
            .map_err(Clone::clone)?
            .load(key)
    }
    pub(crate) fn confirm(&self) -> Result<(), String> {
        self.session
            .get()
            .ok_or("No installed session")?
            .as_ref()
            .map_err(Clone::clone)?
            .confirm()
    }
    pub(crate) fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release)
    }
}
