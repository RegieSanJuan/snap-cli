use super::{LaunchError, LaunchFailure};
use std::env;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BrowserKind {
    Chrome,
    Chromium,
    Edge,
    Brave,
}

impl BrowserKind {
    const ORDER: [Self; 4] = [Self::Chrome, Self::Chromium, Self::Edge, Self::Brave];

    fn command_names(self) -> &'static [&'static str] {
        match self {
            #[cfg(not(windows))]
            Self::Chrome => &["google-chrome", "google-chrome-stable", "chrome"],
            #[cfg(not(windows))]
            Self::Chromium => &["chromium", "chromium-browser"],
            #[cfg(not(windows))]
            Self::Edge => &["microsoft-edge", "microsoft-edge-stable", "msedge"],
            #[cfg(not(windows))]
            Self::Brave => &["brave-browser", "brave-browser-stable", "brave"],
            #[cfg(windows)]
            Self::Chrome => &["chrome.exe"],
            #[cfg(windows)]
            Self::Chromium => &["chrome.exe", "chromium.exe"],
            #[cfg(windows)]
            Self::Edge => &["msedge.exe"],
            #[cfg(windows)]
            Self::Brave => &["brave.exe"],
        }
    }
}

pub(crate) struct DiscoverOpts<'a> {
    pub(crate) path: Option<&'a Path>,
    pub(crate) kind: Option<BrowserKind>,
}

#[derive(Debug)]
pub(crate) struct BrowserExe(PathBuf);

impl BrowserExe {
    fn new(path: PathBuf) -> Self {
        Self(path)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }

    pub(super) fn profile_parent(&self, _home: Option<&Path>) -> io::Result<PathBuf> {
        #[cfg(target_os = "linux")]
        if self.is_snap_chromium() {
            return _home
                .filter(|home| home.is_absolute())
                .map(|home| home.join("snap/chromium/common"))
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::NotFound,
                        "snap Chromium requires an absolute HOME",
                    )
                });
        }
        std::path::absolute(env::temp_dir())
    }

    #[cfg(target_os = "linux")]
    fn is_snap_chromium(&self) -> bool {
        // Keep the shim's filename for invocation. Its symlink target is the
        // generic snap launcher, which dispatches according to argv[0].
        self.0 == Path::new(SNAP_CHROMIUM)
    }

    #[cfg(all(test, unix))]
    pub(super) fn test_path(path: PathBuf) -> Self {
        Self::new(path)
    }
}

#[derive(Debug)]
pub(crate) enum DiscoveryError {
    Override {
        source: &'static str,
        error: io::Error,
    },
    NotFound(Option<BrowserKind>),
}

impl fmt::Display for DiscoveryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Override { source, error } => write!(f, "invalid {source} executable: {error}"),
            Self::NotFound(Some(kind)) => write!(f, "no {kind:?} executable found"),
            Self::NotFound(None) => {
                f.write_str("no Chrome, Chromium, Edge or Brave executable found")
            }
        }
    }
}

impl std::error::Error for DiscoveryError {}

pub(crate) fn discover(opts: &DiscoverOpts<'_>) -> Result<BrowserExe, LaunchError> {
    let override_path = env::var_os("SNAP_BROWSER_PATH");
    let paths = DiscoveryPaths::from_environment();
    resolve(
        opts,
        override_path.as_deref().map(Path::new),
        |kind| paths.candidates(kind),
        matches_kind,
    )
    .map_err(|error| LaunchError {
        failure: LaunchFailure::Discovery(error),
        cleanup: None,
    })
}

fn matches_kind(_kind: BrowserKind, _path: &Path) -> bool {
    #[cfg(windows)]
    if matches!(_kind, BrowserKind::Chrome | BrowserKind::Chromium) {
        return crate::platform::browser_product_name(_path)
            .is_some_and(|name| windows_chrome_product_matches(_kind, &name));
    }
    true
}

#[cfg(any(test, windows))]
fn windows_chrome_product_matches(kind: BrowserKind, product_name: &str) -> bool {
    matches!(
        (kind, product_name),
        (BrowserKind::Chromium, "Chromium")
            | (
                BrowserKind::Chrome,
                "Google Chrome" | "Google Chrome for Testing"
            )
    )
}

fn resolve(
    opts: &DiscoverOpts<'_>,
    environment: Option<&Path>,
    candidates: impl Fn(BrowserKind) -> Vec<PathBuf>,
    matches_kind: impl Fn(BrowserKind, &Path) -> bool,
) -> Result<BrowserExe, DiscoveryError> {
    if let Some((path, source)) = opts
        .path
        .map(|p| (p, "--browser-path"))
        .or_else(|| environment.map(|p| (p, "SNAP_BROWSER_PATH")))
    {
        return executable(path)
            .map(BrowserExe::new)
            .map_err(|error| DiscoveryError::Override { source, error });
    }

    let kinds = opts
        .kind
        .as_ref()
        .map_or(BrowserKind::ORDER.as_slice(), std::slice::from_ref);
    kinds
        .iter()
        .copied()
        .flat_map(|kind| candidates(kind).into_iter().map(move |path| (kind, path)))
        .find_map(|(kind, path)| {
            executable(&path)
                .ok()
                .filter(|path| matches_kind(kind, path))
        })
        .map(BrowserExe::new)
        .ok_or(DiscoveryError::NotFound(opts.kind))
}

fn executable(path: &Path) -> io::Result<PathBuf> {
    let path = std::path::absolute(path)?;
    let metadata = path.metadata()?;
    #[cfg(unix)]
    let executable = {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    };
    #[cfg(windows)]
    let executable = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"));
    if !metadata.is_file() || !executable {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path is not an executable file",
        ));
    }
    Ok(path)
}

#[cfg(target_os = "linux")]
const SNAP_CHROMIUM: &str = "/snap/bin/chromium";

struct DiscoveryPaths {
    path: Vec<PathBuf>,
    #[cfg(target_os = "macos")]
    home: Option<PathBuf>,
    #[cfg(windows)]
    install_roots: Vec<PathBuf>,
}

impl DiscoveryPaths {
    fn from_environment() -> Self {
        Self {
            path: env::var_os("PATH")
                .map(|path| {
                    env::split_paths(&path)
                        .filter(|dir| !dir.as_os_str().is_empty())
                        .collect()
                })
                .unwrap_or_default(),
            #[cfg(target_os = "macos")]
            home: env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|home| home.is_absolute()),
            #[cfg(windows)]
            install_roots: [
                "ProgramW6432",
                "ProgramFiles",
                "ProgramFiles(x86)",
                "LOCALAPPDATA",
            ]
            .into_iter()
            .filter_map(env::var_os)
            .map(PathBuf::from)
            .filter(|root| root.is_absolute())
            .collect(),
        }
    }

    #[cfg(all(test, target_os = "linux"))]
    fn with_path(path: Vec<PathBuf>) -> Self {
        Self { path }
    }

    fn candidates(&self, kind: BrowserKind) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        #[cfg(target_os = "macos")]
        {
            let bundle = match kind {
                BrowserKind::Chrome => "Google Chrome",
                BrowserKind::Chromium => "Chromium",
                BrowserKind::Edge => "Microsoft Edge",
                BrowserKind::Brave => "Brave Browser",
            };
            let relative = format!("Applications/{bundle}.app/Contents/MacOS/{bundle}");
            paths.extend(
                self.home
                    .as_deref()
                    .into_iter()
                    .chain([Path::new("/")])
                    .map(|root| root.join(&relative)),
            );
        }
        #[cfg(windows)]
        {
            let relative = match kind {
                BrowserKind::Chrome => r"Google\Chrome\Application\chrome.exe",
                BrowserKind::Chromium => r"Chromium\Application\chrome.exe",
                BrowserKind::Edge => r"Microsoft\Edge\Application\msedge.exe",
                BrowserKind::Brave => r"BraveSoftware\Brave-Browser\Application\brave.exe",
            };
            paths.extend(self.install_roots.iter().map(|root| root.join(relative)));
            for name in kind.command_names() {
                paths.extend(crate::platform::browser_app_paths(name));
            }
        }
        let path_candidates = self
            .path
            .iter()
            .flat_map(|dir| kind.command_names().iter().map(|name| dir.join(name)));
        paths.extend(path_candidates);
        #[cfg(target_os = "linux")]
        if kind == BrowserKind::Chromium {
            // Ubuntu's distro shims can forward to the snap install. Try
            // the explicit snap shim first in that case so it gets a snap profile.
            if let Some(index) = paths
                .iter()
                .position(|p| p == Path::new("/usr/bin/chromium-browser"))
            {
                paths.insert(index, SNAP_CHROMIUM.into());
            } else {
                paths.push(SNAP_CHROMIUM.into());
            }
        }
        paths
    }
}

#[cfg(test)]
mod tests;
