use super::*;
use std::fs;

#[test]
fn accepts_only_a_bounded_loopback_browser_endpoint() {
    let endpoint = DevToolsEndpoint::parse(
        b"65535\r\n/devtools/browser/8f52c27a-6cdf-4299-b868-de1553298710\r\n",
    )
    .unwrap();
    assert_eq!(endpoint.addr().to_string(), "127.0.0.1:65535");
    assert_eq!(
        endpoint.path(),
        "/devtools/browser/8f52c27a-6cdf-4299-b868-de1553298710"
    );
    for invalid in [
        "0\n/devtools/browser/8f52c27a-6cdf-4299-b868-de1553298710",
        "65536\n/devtools/browser/8f52c27a-6cdf-4299-b868-de1553298710",
        "+1\n/devtools/browser/8f52c27a-6cdf-4299-b868-de1553298710",
        "1 \n/devtools/browser/8f52c27a-6cdf-4299-b868-de1553298710",
        "1\n/devtools/page/id",
        "1\nws://example.test/",
        "1\n/devtools/browser/",
        "1\n/devtools/browser/8f52c27a-6cdf-4299-b868-de1553298",
        "1\n/devtools/browser/8f52c27a-6cdZ-4299-b868-de1553298710",
        "1\n/devtools/browser/8f52c27a-6cdf-4299-b868-de1553298710/other",
        "1\n/devtools/browser/a%20b",
        "1\n/devtools/browser/8f52c27a-6cdf-4299-b868-de1553298710?x=y",
        "1\n/devtools/browser/8f52c27a-6cdf-4299-b868-de1553298710#x",
        "1\n/devtools/browser/8f52c27a-6cdf-4299-b868-de1553298710\n\n",
        "1\n/devtools/browser/8f52c27a-6cdf-4299-b868-de1553298710\r",
        "1\n/devtools/browser/8f52c27a-6cdf-4299-b868-de1553298710\0",
    ] {
        assert!(
            DevToolsEndpoint::parse(invalid.as_bytes()).is_err(),
            "{invalid:?}"
        );
    }
    assert!(DevToolsEndpoint::parse(b"1\n/devtools/browser/\xff").is_err());
    assert!(DevToolsEndpoint::parse(&[b'1'; 1025]).is_err());
}

#[test]
fn startup_waits_for_a_complete_endpoint_and_caps_reads() {
    let profile = profile::Profile::create(&std::env::temp_dir()).unwrap();
    let file = profile.path().join("DevToolsActivePort");
    assert!(read_endpoint(&file).unwrap().is_none());
    fs::write(&file, b"42\n").unwrap();
    assert_eq!(
        read_endpoint(&file).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    fs::write(&file, [b'x'; 1025]).unwrap();
    assert_eq!(
        read_endpoint(&file).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    fs::write(
        &file,
        b"42\n/devtools/browser/8f52c27a-6cdf-4299-b868-de1553298710\n",
    )
    .unwrap();
    assert_eq!(read_endpoint(&file).unwrap().unwrap().addr().port(), 42);
}

#[test]
fn profiles_are_unique_and_private() {
    let first = profile::Profile::create(&std::env::temp_dir()).unwrap();
    let second = profile::Profile::create(&std::env::temp_dir()).unwrap();
    assert_ne!(first.path(), second.path());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            first.path().metadata().unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
    let first_path = first.path().to_owned();
    drop(first);
    assert!(!first_path.exists());
    assert!(second.path().exists());
}

#[test]
fn launch_flags_preserve_profile_and_only_opt_in_to_no_sandbox() {
    let opts = LaunchOpts {
        headed: false,
        viewport: Some((1200, 850)),
        session: "one",
    };
    let profile = Path::new("some profile with spaces");
    let assert_arg =
        |args: &[OsString], flag: &str| assert!(args.iter().any(|arg| arg == flag), "{flag}");
    let headless = launch_args(&opts, profile, false);
    for flag in [
        "--headless",
        "--user-data-dir=some profile with spaces",
        "--remote-debugging-port=0",
        "--remote-debugging-address=127.0.0.1",
        "--window-size=1200,850",
        "--snap-cli-session=one",
        "about:blank",
    ] {
        assert_arg(&headless, flag);
    }
    assert!(!headless.iter().any(|arg| arg == "--no-sandbox"));
    let headed = launch_args(
        &LaunchOpts {
            headed: true,
            viewport: None,
            ..opts
        },
        profile,
        true,
    );
    assert!(!headed.iter().any(|arg| arg == "--headless"));
    assert_arg(&headed, "--window-size=1280,720");
    assert_arg(&headed, "--no-sandbox");
    for value in [
        None,
        Some(OsStr::new("")),
        Some(OsStr::new("true")),
        Some(OsStr::new("01")),
    ] {
        assert!(!no_sandbox_enabled(value));
    }
    assert!(no_sandbox_enabled(Some(OsStr::new("1"))));
}

#[cfg(unix)]
#[test]
fn startup_rejects_symlinked_readiness() {
    use std::os::unix::fs::symlink;
    let profile = profile::Profile::create(&std::env::temp_dir()).unwrap();
    let target = profile.path().join("other");
    let file = profile.path().join("DevToolsActivePort");
    fs::write(
        &target,
        b"42\n/devtools/browser/8f52c27a-6cdf-4299-b868-de1553298710\n",
    )
    .unwrap();
    symlink(&target, &file).unwrap();
    assert_eq!(
        read_endpoint(&file).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
}

#[cfg(unix)]
#[test]
fn failed_launches_remove_the_profile() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = profile::Profile::create(&std::env::temp_dir()).unwrap();
    let executable = fixture.path().join("browser-fixture");
    let opts = LaunchOpts {
        headed: false,
        viewport: None,
        session: "failure",
    };
    let exe = BrowserExe::test_path(executable.clone());
    for (tail, expect_timeout) in [
        ("exit 1", false),
        ("trap '' TERM; exec /bin/sleep 30", true),
    ] {
        fs::write(&executable, format!("#!/bin/sh\nfor arg do\n case $arg in\n  --user-data-dir=*) printf '%s' \"${{arg#*=}}\" > \"$0.profile\";;\n esac\ndone\n{tail}\n")).unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        let deadline = Instant::now() + Duration::from_millis(750);
        let err = launch_in(&exe, &opts, fixture.path(), false, deadline)
            .err()
            .unwrap();
        assert!(Instant::now() < deadline + Duration::from_millis(250));
        assert_eq!(
            matches!(err.failure, LaunchFailure::ReadinessTimeout { .. }),
            expect_timeout
        );
        assert!(err.cleanup.is_none(), "{err}");
        let path = fs::read_to_string(executable.with_extension("profile")).unwrap();
        assert!(!Path::new(&path).exists());
    }
}

#[test]
fn launch_reserves_the_default_viewport_for_callers_that_omit_it() {
    let opts = LaunchOpts {
        headed: false,
        viewport: None,
        session: "one",
    };
    assert!(
        launch_args(&opts, Path::new("profile"), false)
            .iter()
            .any(|arg| arg == "--window-size=1280,720")
    );
}

#[test]
fn startup_reserves_rollback_time_inside_the_caller_deadline() {
    let now = Instant::now();
    let short = now + Duration::from_millis(900);
    assert_eq!(
        readiness_deadline(now, short),
        now + Duration::from_millis(600)
    );
    let long = now + Duration::from_secs(20);
    assert_eq!(readiness_deadline(now, long), now + Duration::from_secs(18));
    assert_eq!(readiness_deadline(now, now), now);
}
