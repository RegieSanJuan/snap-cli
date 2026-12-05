use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const LOCK_RETRY_INTERVAL: Duration = Duration::from_millis(200);
const MAX_LOCK_RETRIES: usize = 5;

pub(super) struct Profile {
    path: PathBuf,
    owned: bool,
}

impl Profile {
    pub(super) fn create(parent: &Path) -> io::Result<Self> {
        for _ in 0..8 {
            let nonce = profile_nonce()?;
            let path = parent.join(format!("snap-cli-{nonce:032x}"));
            match create_private_dir(&path) {
                Ok(()) => return Ok(Self { path, owned: true }),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not allocate unique browser profile",
        ))
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn remove(&mut self, deadline: Instant) -> io::Result<()> {
        if self.owned {
            remove_with_retry(deadline, || fs::remove_dir_all(&self.path), transient_lock)?;
            self.owned = false;
        }
        Ok(())
    }

    pub(super) fn preserve(&mut self) {
        self.owned = false;
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        let _ = self.remove(Instant::now());
    }
}

#[cfg(unix)]
fn profile_nonce() -> io::Result<u128> {
    use std::io::Read;
    let mut bytes = [0; 16];
    fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(u128::from_ne_bytes(bytes))
}

#[cfg(unix)]
fn create_private_dir(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(path)
}

#[cfg(windows)]
use crate::platform::{
    create_private_dir, profile_nonce, transient_profile_lock as transient_lock,
};

#[cfg(unix)]
fn transient_lock(_: &io::Error) -> bool {
    false
}

fn remove_with_retry(
    deadline: Instant,
    mut remove: impl FnMut() -> io::Result<()>,
    transient: impl Fn(&io::Error) -> bool,
) -> io::Result<()> {
    for attempt in 0..=MAX_LOCK_RETRIES {
        match remove() {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if attempt == MAX_LOCK_RETRIES || remaining.is_zero() || !transient(&error) {
                    return Err(error);
                }
                std::thread::sleep(remaining.min(LOCK_RETRY_INTERVAL));
                if Instant::now() >= deadline {
                    return Err(error);
                }
            }
        }
    }
    unreachable!("last attempt always returns")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleanup_retries_transient_locks_and_accepts_an_already_removed_profile() {
        let mut attempts = 0;
        remove_with_retry(
            Instant::now() + Duration::from_secs(2),
            || {
                attempts += 1;
                if attempts == 1 {
                    Err(io::ErrorKind::PermissionDenied.into())
                } else {
                    Err(io::ErrorKind::NotFound.into())
                }
            },
            |error| error.kind() == io::ErrorKind::PermissionDenied,
        )
        .unwrap();
        assert_eq!(attempts, 2);
    }

    #[test]
    fn cleanup_stops_at_the_deadline_even_for_a_transient_error() {
        let mut attempts = 0;
        let deadline = Instant::now() + Duration::from_millis(15);
        let error = remove_with_retry(
            deadline,
            || {
                attempts += 1;
                Err(io::ErrorKind::PermissionDenied.into())
            },
            |_| true,
        )
        .unwrap_err();
        assert_eq!(attempts, 1);
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    }

    #[cfg(windows)]
    #[test]
    fn profile_cleanup_retries_a_real_windows_sharing_lock() {
        use std::os::windows::fs::OpenOptionsExt;

        let mut profile = Profile::create(&std::env::temp_dir()).unwrap();
        let lock = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(0)
            .open(profile.path().join("still-open"))
            .unwrap();
        let error = profile.remove(Instant::now()).unwrap_err();
        assert!(transient_lock(&error), "{error}");
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(250));
            drop(lock);
        });
        profile
            .remove(Instant::now() + Duration::from_secs(2))
            .unwrap();
        release.join().unwrap();
        assert!(!profile.path().exists());
    }
}
