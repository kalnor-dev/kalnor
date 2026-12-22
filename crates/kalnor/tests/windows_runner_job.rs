#![cfg(windows)]

use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use win_custody::{Job, JobLimits, Launch, Process, ProcessAccess, WaitOutcome};

const MODE: &str = "KALNOR_JOB_TEST_MODE";
const DIRECTORY: &str = "KALNOR_JOB_TEST_DIRECTORY";
const DEADLINE: Duration = Duration::from_secs(5);

fn system_root() -> std::ffi::OsString {
    std::env::var_os("SystemRoot").unwrap()
}

fn child_command(mode: &str, cwd: &Path) -> Command {
    let mut child = Command::new(std::env::current_exe().unwrap());
    child
        .args(["--exact", "job_fixture", "--nocapture"])
        .env_clear()
        .env("SystemRoot", system_root())
        .env(MODE, mode)
        .env(DIRECTORY, cwd)
        .current_dir(cwd);
    child
}

fn launch_in_job(job: &Job, cwd: &Path, mode: &str) -> Process {
    let null = win_custody::null_device().unwrap();
    Launch::new(std::env::current_exe().unwrap())
        .args(["--exact", "job_fixture", "--nocapture"])
        .env_clear()
        .env("SystemRoot", system_root())
        .env(MODE, mode)
        .env(DIRECTORY, cwd)
        .current_dir(cwd)
        .stdin(&null)
        .stdout(&null)
        .stderr(&null)
        .create_no_window(true)
        .spawn_in_job(job)
        .unwrap()
}

fn test_job() -> Job {
    Job::create(&JobLimits::new().kill_on_close(true)).unwrap()
}

fn wait_until(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + DEADLINE;
    while !ready() {
        assert!(
            Instant::now() < deadline,
            "fixture did not signal readiness"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

fn process_from_marker(path: &Path) -> Process {
    let mut result = None;
    wait_until(|| {
        result = std::fs::read_to_string(path).ok().and_then(|s| {
            let pid = s.strip_suffix('\n')?.parse().ok()?;
            Process::open(pid, ProcessAccess::QueryLimitedAndSynchronize).ok()
        });
        result.is_some()
    });
    let process = result.unwrap();
    assert_ne!(process.creation_time().unwrap(), 0);
    assert_eq!(
        process.wait(Some(Duration::ZERO)).unwrap(),
        WaitOutcome::TimedOut
    );
    process
}

#[test]
fn job_fixture() {
    let Ok(mode) = std::env::var(MODE) else {
        return;
    };
    let directory = std::path::PathBuf::from(std::env::var_os(DIRECTORY).unwrap());
    match mode.as_str() {
        "leaf" => {
            std::fs::write(directory.join("leaf"), format!("{}\n", std::process::id())).unwrap();
            thread::sleep(Duration::from_secs(20));
        }
        "root" => {
            let mut child = child_command("leaf", &directory).spawn().unwrap();
            child.wait().unwrap();
        }
        "limited-root" => {
            let result = child_command("leaf", &directory).spawn();
            if let Ok(mut child) = result {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("job active-process limit did not prevent child launch");
            }
            std::fs::write(directory.join("limited"), b"launch refused").unwrap();
        }
        "supervisor" => {
            let job = test_job();
            let child = launch_in_job(&job, &directory, "root");
            std::fs::write(
                directory.join("root"),
                format!("{}\n", child.pid().unwrap()),
            )
            .unwrap();
            wait_until(|| directory.join("exit").exists());
            // The OS has to close the job handle. Rust destructors do not run here.
            std::process::exit(73);
        }
        _ => panic!("unknown fixture mode"),
    }
}

#[test]
fn the_first_child_launch_obeys_the_job_limit() {
    let directory = tempfile::tempdir().unwrap();
    let job = Job::create(&JobLimits::new().kill_on_close(true).active_processes(1)).unwrap();
    let root = launch_in_job(&job, directory.path(), "limited-root");
    assert_eq!(root.wait(Some(DEADLINE)).unwrap(), WaitOutcome::Signaled);
    assert_eq!(root.exit_code().unwrap(), Some(0));
    assert!(directory.path().join("limited").exists());
    assert!(!directory.path().join("leaf").exists());
}

#[test]
fn timeout_terminates_direct_descendants_with_stable_handles() {
    let directory = tempfile::tempdir().unwrap();
    let job = test_job();
    let root = launch_in_job(&job, directory.path(), "root");
    let leaf = process_from_marker(&directory.path().join("leaf"));
    assert_eq!(
        root.wait(Some(Duration::from_millis(20))).unwrap(),
        WaitOutcome::TimedOut
    );
    job.terminate(71).unwrap();
    for process in [&root, &leaf] {
        assert_eq!(process.wait(Some(DEADLINE)).unwrap(), WaitOutcome::Signaled);
        assert_eq!(process.exit_code().unwrap(), Some(71));
    }
}

#[test]
fn supervisor_death_closes_job_and_kills_direct_descendants() {
    let directory = tempfile::tempdir().unwrap();
    let mut supervisor = child_command("supervisor", directory.path())
        .spawn()
        .unwrap();
    let root = process_from_marker(&directory.path().join("root"));
    let leaf = process_from_marker(&directory.path().join("leaf"));
    std::fs::write(directory.path().join("exit"), b"exit").unwrap();
    let mut status = None;
    wait_until(|| {
        status = supervisor.try_wait().unwrap();
        status.is_some()
    });
    assert_eq!(status.unwrap().code(), Some(73));
    for process in [&root, &leaf] {
        assert_eq!(process.wait(Some(DEADLINE)).unwrap(), WaitOutcome::Signaled);
    }
}
