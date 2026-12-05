use super::*;
use crate::browser::profile::Profile;
use std::fs;

fn resolve_fixture(
    opts: &DiscoverOpts<'_>,
    environment: Option<&Path>,
    candidates: impl Fn(BrowserKind) -> Vec<PathBuf>,
) -> Result<BrowserExe, DiscoveryError> {
    resolve(opts, environment, candidates, |_, _| true)
}

fn file(root: &Path, name: &str) -> PathBuf {
    let path = root.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, b"fixture").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    path
}

#[test]
fn overrides_are_authoritative_and_kinds_never_fall_back() {
    let root = Profile::create(&env::temp_dir()).unwrap();
    let flag = file(root.path(), "flag.exe");
    let environment = file(root.path(), "environment.exe");
    let missing = root.path().join("missing.exe");
    let mut opts = DiscoverOpts {
        path: Some(&flag),
        kind: Some(BrowserKind::Brave),
    };
    let chrome = file(root.path(), "chrome.exe");
    let candidates = |kind| {
        if kind == BrowserKind::Chrome {
            vec![chrome.clone()]
        } else {
            vec![]
        }
    };
    assert_eq!(
        resolve_fixture(&opts, Some(&environment), candidates)
            .unwrap()
            .path(),
        flag
    );
    opts.path = Some(&missing);
    assert!(matches!(
        resolve_fixture(&opts, Some(&environment), candidates),
        Err(DiscoveryError::Override {
            source: "--browser-path",
            ..
        })
    ));
    opts.path = None;
    assert_eq!(
        resolve_fixture(&opts, Some(&environment), candidates)
            .unwrap()
            .path(),
        environment
    );
    assert!(matches!(
        resolve_fixture(&opts, Some(&missing), candidates),
        Err(DiscoveryError::Override {
            source: "SNAP_BROWSER_PATH",
            ..
        })
    ));
    assert!(matches!(
        resolve_fixture(&opts, Some(Path::new("")), candidates),
        Err(DiscoveryError::Override {
            source: "SNAP_BROWSER_PATH",
            ..
        })
    ));
    assert!(matches!(
        resolve_fixture(&opts, None, candidates),
        Err(DiscoveryError::NotFound(Some(BrowserKind::Brave)))
    ));
    opts.kind = None;
    assert_eq!(
        resolve_fixture(&opts, None, candidates).unwrap().path(),
        chrome
    );
}

#[test]
fn default_order_is_chrome_chromium_edge_brave() {
    let root = Profile::create(&env::temp_dir()).unwrap();
    let paths = ["chrome.exe", "chromium.exe", "msedge.exe", "brave.exe"]
        .map(|name| file(root.path(), name));
    let opts = DiscoverOpts {
        path: None,
        kind: None,
    };
    for (start, expected) in paths.iter().enumerate() {
        let result = resolve_fixture(&opts, None, |kind| {
            let index = BrowserKind::ORDER
                .iter()
                .position(|value| *value == kind)
                .unwrap();
            (index >= start)
                .then(|| paths[index].clone())
                .into_iter()
                .collect()
        })
        .unwrap();
        assert_eq!(result.path(), expected);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn linux_path_names_and_snap_profiles() {
    let root = Profile::create(&env::temp_dir()).unwrap();
    let chrome = file(root.path(), "google-chrome-stable");
    let brave = file(root.path(), "brave-browser");
    let options = DiscoveryPaths::with_path(vec![root.path().to_owned()]);
    assert!(options.candidates(BrowserKind::Chrome).contains(&chrome));
    assert!(options.candidates(BrowserKind::Brave).contains(&brave));
    let candidates = options.candidates(BrowserKind::Chromium);
    assert!(candidates.contains(&PathBuf::from("/snap/bin/chromium")));
    let browser = BrowserExe::new(PathBuf::from("/snap/bin/chromium"));
    assert_eq!(
        browser.profile_parent(Some(root.path())).unwrap(),
        root.path().join("snap/chromium/common")
    );
    assert!(browser.profile_parent(None).is_err());
}

#[cfg(target_os = "macos")]
#[test]
fn macos_searches_brand_bundles_in_user_and_system_applications() {
    let root = Profile::create(&env::temp_dir()).unwrap();
    let paths = DiscoveryPaths {
        home: Some(root.path().to_owned()),
        path: Vec::new(),
    };
    for (kind, bundle) in BrowserKind::ORDER.into_iter().zip([
        "Google Chrome",
        "Chromium",
        "Microsoft Edge",
        "Brave Browser",
    ]) {
        let relative = format!("Applications/{bundle}.app/Contents/MacOS/{bundle}");
        let user_app = file(root.path(), &relative);
        assert!(paths.candidates(kind).contains(&user_app));
        assert!(
            paths
                .candidates(kind)
                .contains(&Path::new("/").join(relative))
        );
    }
}

#[cfg(windows)]
#[test]
fn windows_standard_installs_cover_system_and_per_user_paths() {
    let paths = DiscoveryPaths {
        install_roots: ["C:\\PF", "C:\\PF86", "C:\\Local"]
            .map(PathBuf::from)
            .into(),
        path: Vec::new(),
    };
    for (kind, suffix) in BrowserKind::ORDER.into_iter().zip([
        "Google\\Chrome\\Application\\chrome.exe",
        "Chromium\\Application\\chrome.exe",
        "Microsoft\\Edge\\Application\\msedge.exe",
        "BraveSoftware\\Brave-Browser\\Application\\brave.exe",
    ]) {
        let candidates = paths.candidates(kind);
        for root in &paths.install_roots {
            assert!(candidates.contains(&root.join(suffix)));
        }
    }
}

#[test]
fn windows_shared_chrome_executable_name_requires_matching_product() {
    let root = Profile::create(&env::temp_dir()).unwrap();
    let chrome = file(root.path(), "google/chrome.exe");
    let testing = file(root.path(), "testing/chrome.exe");
    let chromium = file(root.path(), "upstream/chrome.exe");
    let unknown = file(root.path(), "unknown/chrome.exe");
    let matches = |kind, path: &Path| {
        let product = if path == chrome {
            "Google Chrome"
        } else if path == testing {
            "Google Chrome for Testing"
        } else if path == chromium {
            "Chromium"
        } else {
            ""
        };
        windows_chrome_product_matches(kind, product)
    };
    for (kind, order, expected) in [
        (
            BrowserKind::Chromium,
            vec![&unknown, &chrome, &testing, &chromium],
            &chromium,
        ),
        (
            BrowserKind::Chrome,
            vec![&chromium, &unknown, &chrome, &testing],
            &chrome,
        ),
        (BrowserKind::Chrome, vec![&testing], &testing),
    ] {
        let opts = DiscoverOpts {
            path: None,
            kind: Some(kind),
        };
        let result = resolve(
            &opts,
            None,
            |_| order.iter().map(|path| (*path).clone()).collect(),
            matches,
        )
        .unwrap();
        assert_eq!(result.path(), expected);
    }
    let override_opts = DiscoverOpts {
        path: Some(&unknown),
        kind: Some(BrowserKind::Chromium),
    };
    assert_eq!(
        resolve(&override_opts, None, |_| vec![], matches)
            .unwrap()
            .path(),
        unknown
    );
}

#[cfg(windows)]
#[test]
fn windows_chromium_candidates_include_the_upstream_executable_name() {
    let paths = DiscoveryPaths {
        path: vec![PathBuf::from(r"C:\fixture\PATH")],
        install_roots: vec![],
    };
    let candidates = paths.candidates(BrowserKind::Chromium);
    assert!(candidates.contains(&paths.path[0].join("chrome.exe")));
    assert!(candidates.contains(&paths.path[0].join("chromium.exe")));
}
