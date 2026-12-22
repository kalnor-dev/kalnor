#![cfg(windows)]

use std::io::ErrorKind;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::time::Duration;

use win_custody::{AppContainerAccess, AppContainerProfile, Job, JobLimits, Launch, WaitOutcome};

const FIXTURE: &str = "KALNOR_CONTAINER_FIXTURE";
const ADDRESS: &str = "KALNOR_CONTAINER_ADDRESS";
const DEADLINE: Duration = Duration::from_secs(5);

struct TemporaryProfile(Option<AppContainerProfile>);

impl Drop for TemporaryProfile {
    fn drop(&mut self) {
        if let Some(profile) = self.0.take() {
            let _ = profile.delete();
        }
    }
}

#[test]
fn container_fixture() {
    let Some(fixture) = std::env::var_os(FIXTURE).map(PathBuf::from) else {
        return;
    };
    let addr: SocketAddr = std::env::var(ADDRESS).unwrap().parse().unwrap();
    assert_eq!(std::fs::read(fixture.join("allowed")).unwrap(), b"input");
    assert_eq!(
        std::fs::read(fixture.join("denied")).unwrap_err().kind(),
        ErrorKind::PermissionDenied
    );
    assert_eq!(
        std::fs::write(fixture.join("allowed"), b"modified")
            .unwrap_err()
            .kind(),
        ErrorKind::PermissionDenied
    );
    let error = TcpStream::connect_timeout(&addr, Duration::from_secs(1)).unwrap_err();
    assert!(
        error.raw_os_error() == Some(10013) || error.kind() == ErrorKind::TimedOut,
        "unexpected loopback error: {error}"
    );
}

#[test]
fn no_capability_container_denies_fixture_files_and_loopback() {
    let fixture = tempfile::tempdir().unwrap();
    let executable = fixture.path().join("fixture.exe");
    std::fs::copy(std::env::current_exe().unwrap(), &executable).unwrap();
    let allowed = fixture.path().join("allowed");
    let denied = fixture.path().join("denied");
    std::fs::write(&allowed, b"input").unwrap();
    std::fs::write(&denied, b"private fixture").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let control = TcpStream::connect_timeout(&addr, DEADLINE).unwrap();
    drop(listener.accept().unwrap());
    drop(control);

    let name = format!(
        "kalnor.test.{}",
        fixture.path().file_name().unwrap().to_str().unwrap()
    );
    let profile = AppContainerProfile::create_or_open(
        &name,
        "Kalnor synthetic test",
        "No-capability synthetic isolation test",
    )
    .unwrap();
    assert!(profile.was_created(), "test must own a new profile");
    let mut guard = TemporaryProfile(Some(profile));
    let profile = guard.0.as_ref().unwrap();
    profile
        .grant_path(&executable, AppContainerAccess::ReadExecute)
        .unwrap();
    profile
        .grant_path(&allowed, AppContainerAccess::Read)
        .unwrap();
    let job = Job::create(&JobLimits::new().kill_on_close(true)).unwrap();
    let null = win_custody::null_device().unwrap();
    let (read, write) = win_custody::anonymous_pipe().unwrap();
    let mut launch = Launch::new(executable);
    launch
        .args(["--exact", "container_fixture", "--nocapture"])
        .env_clear()
        .env("SystemRoot", std::env::var_os("SystemRoot").unwrap())
        .env("SystemDrive", std::env::var_os("SystemDrive").unwrap())
        .env("USERPROFILE", fixture.path())
        .env("LOCALAPPDATA", fixture.path())
        .env("APPDATA", fixture.path())
        .current_dir(fixture.path())
        .env(FIXTURE, fixture.path())
        .env(ADDRESS, addr.to_string())
        .app_container(profile)
        .stdin(&null)
        .stdout(&write)
        .stderr(&write)
        .create_no_window(true);
    let child = launch.spawn_suspended_in_job(&job).unwrap();
    assert!(child.process().is_app_container().unwrap());
    let child = child.resume().unwrap();
    drop(launch);
    drop(write);
    assert_eq!(child.wait(Some(DEADLINE)).unwrap(), WaitOutcome::Signaled);
    let output = win_custody::read_to_end_bounded(&read, 4096).unwrap();
    assert_eq!(
        child.exit_code().unwrap(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output)
    );
    assert_eq!(std::fs::read(&allowed).unwrap(), b"input");
    assert_eq!(std::fs::read(&denied).unwrap(), b"private fixture");
    guard.0.take().unwrap().delete().unwrap();
    fixture.close().unwrap();
}
