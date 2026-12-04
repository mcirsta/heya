use super::*;
use std::io::{BufRead, BufReader};
use windows::Win32::{
    Foundation::WAIT_OBJECT_0,
    System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
    },
};

#[test]
#[ignore = "subprocess fixture, invoked only by the helper-lifetime regression"]
fn helper_sleeper_child() {
    if std::env::var_os("HEYA_TEST_HELPER_SLEEPER").is_some() {
        // Never reads stdin, so only the job can end it.
        loop {
            std::thread::sleep(std::time::Duration::from_secs(60));
        }
    }
}

#[tokio::test]
#[ignore = "subprocess fixture, invoked only by the helper-lifetime regression"]
async fn helper_parent_child() {
    if std::env::var_os("HEYA_TEST_HELPER_PARENT").is_none() {
        return;
    }
    let mut pids = Vec::new();
    let mut children = Vec::new();
    // Two helpers: the second starts while the job already exists, so an
    // inheritable job handle would keep the job alive through it.
    for _ in 0..2 {
        let child = tokio::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "windows_native::tests::helper_sleeper_child",
                "--ignored",
            ])
            .env("HEYA_TEST_HELPER_SLEEPER", "1")
            .env_remove("HEYA_TEST_HELPER_PARENT")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        tie_helper_to_heya(&child);
        pids.push(child.id().unwrap().to_string());
        children.push(child);
    }
    println!("helper-pids={}", pids.join(","));
    tokio::time::sleep(std::time::Duration::from_secs(60)).await;
}

/// Ends any helper that survived, so a failing run leaves nothing behind.
struct Survivors(Vec<HANDLE>);
impl Drop for Survivors {
    fn drop(&mut self) {
        for process in &self.0 {
            unsafe {
                let _ = TerminateProcess(*process, 1);
                let _ = CloseHandle(*process);
            }
        }
    }
}

/// Heya ends abruptly (TerminateProcess: no destructors, no kill_on_drop), and
/// its helpers end with it, even though they never read stdin.
#[test]
fn tied_helpers_end_when_heya_is_terminated() {
    let mut parent = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "windows_native::tests::helper_parent_child",
            "--ignored",
            "--nocapture",
        ])
        .env("HEYA_TEST_HELPER_PARENT", "1")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let pids = BufReader::new(parent.stdout.take().unwrap())
        .lines()
        .map_while(Result::ok)
        .find_map(|line| line.strip_prefix("helper-pids=").map(str::to_owned))
        .expect("the parent fixture reports its helpers");
    // The parent still holds the helpers' handles, so their IDs are not reused yet.
    let helpers = Survivors(
        pids.split(',')
            .map(|pid| unsafe {
                OpenProcess(
                    PROCESS_SYNCHRONIZE | PROCESS_TERMINATE,
                    false,
                    pid.parse().unwrap(),
                )
                .unwrap()
            })
            .collect(),
    );
    parent.kill().unwrap();
    parent.wait().unwrap();
    for process in &helpers.0 {
        assert_eq!(
            unsafe { WaitForSingleObject(*process, 10_000) },
            WAIT_OBJECT_0,
            "a helper outlived Heya"
        );
    }
}
