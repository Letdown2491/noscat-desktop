//! The app's own records on disk: chats, transfers and the member cache.
//! Sealed with the device's storage key when the keyring has one (like the
//! identity and mesh state), always written owner-only and atomically (a
//! temp file renamed over the old one), so a crash mid-write leaves the
//! previous file, never half of one.
//!
//! A file that is there but does not load is copied aside to
//! `<name>.bad` before the app starts over with nothing: the next save
//! would otherwise replace it, and with it the only copy. A sealed file
//! this run has no key for (the keyring locked or unavailable) is not
//! corrupt: [`load`] reports it as [`Locked`], and the app neither moves
//! it nor writes over it.

use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;

/// A sealed file this run cannot open: no storage key, or another one.
#[derive(Debug)]
pub struct Locked;

/// Load `path`, or the default when it is missing or does not load;
/// [`Locked`] when it is sealed with a key this run lacks.
pub fn load<T: DeserializeOwned + Default>(path: &Path) -> Result<T, Locked> {
    let bytes = match noscat_core::fsutil::read_secret(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(T::default()),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            eprintln!("{} is sealed and cannot be opened now ({e}); left as it is", path.display());
            return Err(Locked);
        }
        Err(e) => {
            keep_aside(path, &e.to_string());
            return Ok(T::default());
        }
    };
    match serde_json::from_slice(&bytes) {
        Ok(v) => Ok(v),
        Err(e) => {
            keep_aside(path, &e.to_string());
            Ok(T::default())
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

/// Files' contents taken at one moment: `seq` orders batches, `epoch`
/// counts Forgets (a batch from before one is never written).
pub struct Batch {
    pub epoch: u64,
    pub seq: u64,
    pub jobs: Jobs,
}

/// Writes batches one at a time, from any thread, never an older one over
/// a newer one (the periodic saver and the quit flush can overlap), and
/// nothing from before a Forget after it.
#[derive(Default)]
pub struct Writer {
    state: std::sync::Mutex<WriterState>,
}

#[derive(Default)]
struct WriterState {
    epoch: u64,
    written: std::collections::HashMap<PathBuf, u64>,
}

impl Writer {
    /// Write a batch; failures are reported, not fatal (the next change
    /// tries again).
    pub fn write(&self, batch: Batch) {
        let mut st = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if batch.epoch < st.epoch {
            return;
        }
        st.epoch = batch.epoch;
        for (path, json) in batch.jobs {
            if st.written.get(&path).is_some_and(|s| *s >= batch.seq) {
                continue;
            }
            match save(&path, &json) {
                Ok(()) => {
                    st.written.insert(path, batch.seq);
                }
                Err(e) => eprintln!("could not save {}: {e}", path.display()),
            }
        }
    }

    /// Delete `paths` once any write under way is done, and refuse every
    /// batch from before `epoch`.
    pub fn forget(&self, epoch: u64, paths: &[PathBuf]) {
        let mut st = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        st.epoch = st.epoch.max(epoch);
        st.written.clear();
        for p in paths {
            let _ = std::fs::remove_file(p);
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
        assert_eq!(load::<Vec<u32>>(&path).unwrap(), Vec::<u32>::new());
        save(&path, b"[1,2,3]").unwrap();
        assert_eq!(load::<Vec<u32>>(&path).unwrap(), vec![1, 2, 3]);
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
        assert_eq!(load::<Vec<u32>>(&path).unwrap(), Vec::<u32>::new());
        assert_eq!(std::fs::read(d.join("chats.json.bad")).unwrap(), b"{not json");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_sealed_file_without_its_key_is_locked_not_bad() {
        let d = dir("locked");
        let path = d.join("chats.json");
        // A sealed file as the app writes one with a key; this test
        // process has none set.
        let mut sealed = b"noscat-sealed-v1\n".to_vec();
        sealed.extend_from_slice(&[0u8; 40]);
        std::fs::write(&path, &sealed).unwrap();
        assert!(load::<Vec<u32>>(&path).is_err());
        assert!(!d.join("chats.json.bad").exists(), "not moved aside");
        assert_eq!(std::fs::read(&path).unwrap(), sealed, "left as it is");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_writer_keeps_the_newest_and_honours_forget() {
        let d = dir("writer");
        let path = d.join("x.json");
        let w = Writer::default();
        let batch = |epoch, seq, body: &[u8]| Batch { epoch, seq, jobs: vec![(path.clone(), body.to_vec())] };
        w.write(batch(0, 2, b"[2]"));
        w.write(batch(0, 1, b"[1]"));
        assert_eq!(load::<Vec<u32>>(&path).unwrap(), vec![2], "an older batch never lands over a newer one");
        w.forget(1, std::slice::from_ref(&path));
        w.write(batch(0, 3, b"[3]"));
        assert!(!path.exists(), "nothing from before the forget comes back");
        w.write(batch(1, 4, b"[4]"));
        assert_eq!(load::<Vec<u32>>(&path).unwrap(), vec![4]);
        let _ = std::fs::remove_dir_all(&d);
    }
}
