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
    #[serde(default)]
    demand: Option<BundledCatalog>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BundledCatalog {
    catalog: String,
    signature: Vec<u8>,
}

struct Stream {
    base: reqwest::Url,
    selection: catalog::Selection,
    client: OnceLock<Result<Client, String>>,
}

fn endpoint(text: &str) -> Result<reqwest::Url, String> {
    let base = reqwest::Url::parse(text).map_err(|e| e.to_string())?;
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
    Ok(base)
}

fn http() -> Result<Client, String> {
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| e.to_string())
}

impl Stream {
    fn open(profile: &Profile, descriptor: BundledCatalog) -> Result<Self, String> {
        let features = profile
            .features
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>();
        let ids = profile
            .packages
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>();
        let selection = catalog::verify(
            descriptor.catalog.as_bytes(),
            &descriptor.signature,
            &profile.key,
            &features,
            &ids,
        )?;
        if selection.id != profile.id {
            return Err("Content identifier mismatch".into());
        }
        Ok(Self {
            base: endpoint(&profile.base)?,
            selection,
            client: OnceLock::new(),
        })
    }

    fn block(&self, hash: &str, bytes: usize) -> Result<Vec<u8>, String> {
        let client = self
            .client
            .get_or_init(http)
            .as_ref()
            .map_err(Clone::clone)?;
        let url = self
            .base
            .join(&format!("blocks/{hash}.gz"))
            .map_err(|e| e.to_string())?;
        let response = client.get(url).send().map_err(|e| e.to_string())?;
        let limit = (bytes + 4096) as u64;
        if response.status() != 200 || response.content_length().is_some_and(|n| n > limit) {
            return Err(format!(
                "Failed to fetch block {hash} ({})",
                response.status()
            ));
        }
        let mut data = Vec::with_capacity(bytes);
        flate2::read::GzDecoder::new(response.take(limit))
            .take(bytes as u64 + 1)
            .read_to_end(&mut data)
            .map_err(|e| e.to_string())?;
        Ok(data)
    }
}

pub(crate) struct Source {
    profile: Profile,
    stream: Option<Stream>,
    cache: PathBuf,
    session: OnceLock<Result<disk::Installed, String>>,
    cancelled: AtomicBool,
}

impl Source {
    pub(crate) fn new(root: &Path, save: &Path) -> Result<Self, String> {
        let bytes = std::fs::read(root.join("content.json")).map_err(|e| e.to_string())?;
        let mut profile: Profile = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        let stream = profile
            .demand
            .take()
            .map(|d| Stream::open(&profile, d))
            .transpose()?;
        let cache = save
            .parent()
            .ok_or("Missing save directory")?
            .join("packages");
        let cache = disk::publisher_root(&cache, &profile.key);
        Ok(Self {
            profile,
            stream,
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
        let base = endpoint(&p.base)?;
        let client = http()?;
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
        if let Some(stream) = &self.stream {
            return disk::load_on_demand(&self.cache, &stream.selection, key, |hash, bytes| {
                if self.cancelled.load(Ordering::Acquire) {
                    return Err("Cancelled".into());
                }
                let data = stream.block(hash, bytes)?;
                if self.cancelled.load(Ordering::Acquire) {
                    return Err("Cancelled".into());
                }
                Ok(data)
            });
        }
        self.session
            .get_or_init(|| self.open())
            .as_ref()
            .map_err(Clone::clone)?
            .load(key)
    }
    pub(crate) fn confirm(&self) -> Result<(), String> {
        // The bundled catalog is immutable. There is no staged generation to commit.
        if self.stream.is_some() {
            return Ok(());
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transport_policy() {
        assert!(endpoint("http://127.0.0.1:8000/").is_ok());
        assert!(endpoint("https://example.org/files/").is_ok());
        for url in [
            "http://example.org/",
            "https://user@example.org/",
            "https://example.org/a",
            "https://example.org/?x",
        ] {
            assert!(endpoint(url).is_err());
        }
    }

    #[test]
    #[ignore = "requires a trusted profile directory and a public catalog file key"]
    fn demand_delivery() {
        let root = PathBuf::from(std::env::var_os("ENGINE_TEST_PROFILE").unwrap());
        let key = std::env::var("ENGINE_TEST_ASSET").unwrap();
        let temp = std::env::temp_dir().join(format!(
            "demand-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir(&temp).unwrap();
        let save = temp.join("test.save");
        let source = Source::new(&root, &save).unwrap();
        let stream = source.stream.as_ref().unwrap();
        assert!(stream.client.get().is_none());
        let bytes = source.read(&key).unwrap();
        assert!(!bytes.is_empty());
        assert!(stream.client.get().is_some());
        source.confirm().unwrap();
        let offline = Source::new(&root, &save).unwrap();
        assert_eq!(offline.read(&key).unwrap(), bytes);
        assert!(offline.stream.as_ref().unwrap().client.get().is_none());
        std::fs::remove_dir_all(temp).unwrap();
    }
}
