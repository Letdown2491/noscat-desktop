//! The app's own records on disk: chats, transfers and the member cache.
//! Sealed with the device's storage key when the keyring has one (like the
//! identity and mesh state), always written owner-only and atomically (a
//! temp file renamed over the old one), so a crash mid-write leaves the
//! previous file, never half of one.
//!
//! A file that is there but does not load is copied aside to
//! `<name>.bad` before the app starts over with nothing: the next save
//! would otherwise replace it, and with it the only copy.

use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;

/// Load `path`, or the default when it is missing or does not load.
pub fn load<T: DeserializeOwned + Default>(path: &Path) -> T {
    let bytes = match noscat_core::fsutil::read_secret(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return T::default(),
        Err(e) => {
            keep_aside(path, &e.to_string());
            return T::default();
        }
    };
    match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(e) => {
            keep_aside(path, &e.to_string());
            T::default()
        }
    }
}

fn keep_aside(path: &Path, why: &str) {
    let mut bad = path.as_os_str().to_owned();
    bad.push(".bad");
    let bad = PathBuf::from(bad);
    match std::fs::copy(path, &bad) {
        Ok(_) => eprintln!("{} did not load ({why}); kept as {}", path.display(), bad.display()),
        Err(e) => eprintln!("{} did not load ({why}), and could not be kept aside: {e}", path.display()),
    }
}

/// Write `json` to `path` (sealed when a storage key is set).
pub fn save(path: &Path, json: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    noscat_core::fsutil::write_secret(path, json)
}

/// Writes waiting for the saver: the newest contents of each file.
pub type Jobs = Vec<(PathBuf, Vec<u8>)>;

/// Write each job; failures are reported, not fatal (the next change
/// tries again).
pub fn write_all(jobs: Jobs) {
    for (path, json) in jobs {
        if let Err(e) = save(&path, &json) {
            eprintln!("could not save {}: {e}", path.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("noscat-desktop-store-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn round_trip_and_missing_is_default() {
        let d = dir("rt");
        let path = d.join("x.json");
        assert_eq!(load::<Vec<u32>>(&path), Vec::<u32>::new());
        save(&path, b"[1,2,3]").unwrap();
        assert_eq!(load::<Vec<u32>>(&path), vec![1, 2, 3]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_bad_file_is_kept_aside() {
        let d = dir("bad");
        let path = d.join("chats.json");
        std::fs::write(&path, b"{not json").unwrap();
        assert_eq!(load::<Vec<u32>>(&path), Vec::<u32>::new());
        assert_eq!(std::fs::read(d.join("chats.json.bad")).unwrap(), b"{not json");
        let _ = std::fs::remove_dir_all(&d);
    }
}
