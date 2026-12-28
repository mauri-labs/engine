//! Shared native bundle IO. Path checks and reads stay off the winit host so
//! Android and other native surfaces can load assets without a desktop window.
use std::path::{Component, Path, PathBuf};
#[cfg(feature = "native-content")]
use std::sync::Arc;

#[derive(Clone)]
pub(crate) enum Assets {
    Local(PathBuf),
    #[cfg(feature = "native-content")]
    Installed(Arc<crate::content::Source>),
    #[cfg(all(
        feature = "native-content",
        any(target_vendor = "apple", target_os = "android", windows)
    ))]
    Verified(Arc<crate::content::disk::Installed>),
}

impl Assets {
    pub(crate) fn open(root: PathBuf, _save: &Path) -> Result<Self, String> {
        #[cfg(feature = "native-content")]
        if root.join("content.json").is_file() {
            return crate::content::Source::new(&root, _save).map(|s| Self::Installed(Arc::new(s)));
        }
        Ok(Self::Local(root))
    }
    pub(crate) fn read(&self, key: &str) -> Result<Vec<u8>, String> {
        match self {
            Self::Local(root) => read_asset(root, key),
            #[cfg(feature = "native-content")]
            Self::Installed(s) => s.read(key),
            #[cfg(all(
                feature = "native-content",
                any(target_vendor = "apple", target_os = "android", windows)
            ))]
            Self::Verified(v) => v.load(key),
        }
    }
    pub(crate) fn confirm(&self) -> Result<(), String> {
        match self {
            Self::Local(_) => Ok(()),
            #[cfg(feature = "native-content")]
            Self::Installed(s) => s.confirm(),
            #[cfg(all(
                feature = "native-content",
                any(target_vendor = "apple", target_os = "android", windows)
            ))]
            Self::Verified(v) => v.confirm(),
        }
    }
    pub(crate) fn cancel(&self) {
        #[cfg(feature = "native-content")]
        if let Self::Installed(s) = self {
            s.cancel()
        }
    }
}

pub(crate) fn read_asset(root: &Path, rel: &str) -> Result<Vec<u8>, String> {
    use std::io::{Read, Seek, SeekFrom};
    let Some((name, range)) = rel.rsplit_once('#') else {
        return std::fs::read(resolve_asset(root, rel)?).map_err(|e| e.to_string());
    };
    let (offset, length) = range.split_once(':').ok_or("Malformed asset range")?;
    let offset = offset.parse::<u64>().map_err(|e| e.to_string())?;
    let length = length.parse::<usize>().map_err(|e| e.to_string())?;
    let mut file = std::fs::File::open(resolve_asset(root, name)?).map_err(|e| e.to_string())?;
    let bytes = file.metadata().map_err(|e| e.to_string())?.len();
    if length == 0
        || length > 128 * 1024 * 1024
        || offset
            .checked_add(length as u64)
            .is_none_or(|end| end > bytes)
    {
        return Err(format!("Invalid range in {rel}"));
    }
    file.seek(SeekFrom::Start(offset))
        .map_err(|e| e.to_string())?;
    let mut data = vec![0; length];
    file.read_exact(&mut data).map_err(|e| e.to_string())?;
    Ok(data)
}

fn resolve_asset(root: &Path, rel: &str) -> Result<PathBuf, String> {
    if rel.is_empty() {
        return Err("Asset path is empty".into());
    }
    let requested = Path::new(rel);
    if requested.is_absolute()
        || requested
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err(format!("Asset path must stay inside the bundle: {rel}"));
    }
    let resolved = root
        .join(requested)
        .canonicalize()
        .map_err(|e| format!("{rel}: {e}"))?;
    if !resolved.starts_with(root) {
        return Err(format!("Asset path outside bundle: {rel}"));
    }
    if !resolved.is_file() {
        return Err(format!("Asset is not a file: {rel}"));
    }
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

    struct TempRoot(PathBuf);
    impl TempRoot {
        fn new() -> Self {
            let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "mauri-native-assets-{}-{}-{}",
                std::process::id(),
                id,
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path.canonicalize().unwrap())
        }
    }
    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn bundle_paths_stay_inside_the_root() {
        let root = TempRoot::new();
        fs::create_dir_all(root.0.join("scenes")).unwrap();
        fs::write(root.0.join("scenes/main.json"), b"{\"ok\":true}").unwrap();
        assert_eq!(
            read_asset(&root.0, "scenes/main.json").unwrap(),
            b"{\"ok\":true}"
        );
        assert_eq!(read_asset(&root.0, "scenes/main.json#1:2").unwrap(), b"\"o");
        assert!(read_asset(&root.0, "").is_err());
        assert!(read_asset(&root.0, "../scenes/main.json").is_err());
        assert!(read_asset(&root.0, "/scenes/main.json").is_err());
        assert!(read_asset(&root.0, "scenes").is_err());
        assert!(read_asset(&root.0, "scenes/main.json#1").is_err());
        assert!(read_asset(&root.0, "scenes/main.json#0:99").is_err());
        let assets = Assets::open(root.0.clone(), &root.0.join("save")).unwrap();
        assert_eq!(assets.read("scenes/main.json").unwrap(), b"{\"ok\":true}");
        assets.confirm().unwrap();
        assets.cancel();
    }
}
