use super::*;
use std::cell::Cell;
use std::io::Write;
use std::ops::ControlFlow::{Break, Continue};
use std::os::windows::fs::OpenOptionsExt;
use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::System::Threading::{CreateEventW, OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};

const MODE: &str = "DRAWER_PROCESS_TEST_MODE";
const LIMIT: Duration = Duration::from_secs(15);
const BINARY: &[u8] = b"\x89PNG\r\n\x1a\n\0\xff\x80\xfe\0";

// Re-enter just this test in a hidden child. Nothing in the real executable
// recognizes these modes. The harness writes its own banner to stdout.
fn command(mode: &str) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.args(["--exact", "platform::process::tests::fixture", "--quiet", "--nocapture"]);
    command.env(MODE, mode).creation_flags(CREATE_NO_WINDOW);
    command
}

fn helper<'a>(mode: &str) -> Helper<'a> {
    Helper::from_command(command(mode)).timeout(LIMIT)
}

#[test]
fn fixture() {
    let Ok(mode) = std::env::var(MODE) else { return };
    match mode.as_str() {
        "tree" => {
            // Immediately inherit the two pipes, just as a shim's child can.
            let mut next = command("block").spawn().unwrap();
            next.wait().unwrap();
        }
        "block" => {
            eprintln!("{}", std::process::id());
            thread::sleep(LIMIT * 3);
        }
        "silent" => thread::sleep(LIMIT * 3),
        "partial" => {
            let mut file = std::fs::OpenOptions::new().write(true).create_new(true).share_mode(0).open(partial(std::process::id())).unwrap();
            file.write_all(b"unfinished").unwrap();
            println!("\npartial={}", std::process::id());
            io::stdout().flush().unwrap();
            thread::sleep(LIMIT * 3);
        }
        "both" => {
            let err = thread::spawn(|| io::stderr().write_all(&vec![b'e'; 512 * 1024]).unwrap());
            io::stdout().write_all(&vec![b'o'; 512 * 1024]).unwrap();
            err.join().unwrap();
        }
        "bytes" => {
            io::stdout().write_all(BINARY).unwrap();
            io::stderr().write_all(b"first\r\n\nbad \xff\nlast").unwrap();
            io::stdout().flush().unwrap();
            std::process::exit(3);
        }
        _ => panic!("unknown fixture"),
    }
    std::process::exit(0);
}

fn observe(pid: u32) -> OwnedHandle {
    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    assert!(!handle.is_null(), "{}", io::Error::last_os_error());
    unsafe { OwnedHandle::from_raw_handle(handle) }
}

fn ended(process: OwnedHandle) {
    assert_eq!(unsafe { WaitForSingleObject(process.as_raw_handle(), 5000) }, WAIT_OBJECT_0);
}

#[test]
fn cancel_before_and_during_spawn() {
    let result = Helper::new("nonexistent-drawer-helper.exe").args(["unused"]).on_spawn(&|_| panic!("spawned")).run(&|| true);
    assert!(matches!(result, Err(HelperError::Canceled)));

    let child = Cell::new(None);
    let stop = Cell::new(false);
    let result = helper("block").on_spawn(&|c| {
        child.set(Some(observe(c.id())));
        stop.set(true);
    }).run(&|| stop.get());
    assert!(matches!(result, Err(HelperError::Canceled)));
    ended(child.take().unwrap());
}

#[test]
fn assignment_failure_never_resumes() {
    // A real handle of the wrong type makes Windows reject assignment.
    let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
    assert!(!event.is_null());
    let bogus = Job(unsafe { OwnedHandle::from_raw_handle(event) });
    let mut child = None;
    let result = bogus.spawn_with(&mut command("block"), &|| false, |c| child = Some(observe(c.id())), |_| panic!("resumed"));
    assert!(matches!(result, Err(HelperError::Failed(_))));
    ended(child.unwrap());
}

#[test]
fn assigned_before_resume_and_reaped_if_resume_fails() {
    let job = Job::new().unwrap();
    let mut child = None;
    let result = job.spawn_with(&mut command("block"), &|| false, |c| child = Some(observe(c.id())), |process| {
        let mut assigned = 0;
        assert_ne!(unsafe { IsProcessInJob(process, job.0.as_raw_handle(), &mut assigned) }, 0);
        assert_ne!(assigned, 0);
        -1
    });
    assert!(matches!(result, Err(HelperError::Failed(_))));
    ended(child.unwrap());
}

#[test]
fn cancel_at_resume_reaps_the_child() {
    let job = Job::new().unwrap();
    let stop = Cell::new(false);
    let mut child = None;
    let result = job.spawn_with(&mut command("block"), &|| stop.get(), |c| child = Some(observe(c.id())), |process| {
        let status = unsafe { NtResumeProcess(process) };
        stop.set(true);
        status
    });
    assert!(matches!(result, Err(HelperError::Canceled)));
    ended(child.unwrap());
}

#[test]
fn cancel_after_grandchild_starts_leaves_other_job_running() {
    let other = Job::new().unwrap();
    let independent = other.spawn(&mut command("silent"), &|| false, |_| {}).unwrap();
    let child = Cell::new(None);
    let mut grandchild = None;
    let stop = Cell::new(false);
    let result = helper("tree")
        .on_spawn(&|c| child.set(Some(observe(c.id()))))
        .on_line(Stream::Stderr, |line| {
            grandchild = Some(observe(line.parse().unwrap()));
            stop.set(true);
            Continue(())
        })
        .run(&|| stop.get());
    assert!(matches!(result, Err(HelperError::Canceled)), "{result:?}");
    ended(child.take().unwrap());
    ended(grandchild.unwrap());
    assert_eq!(unsafe { WaitForSingleObject(independent.as_raw_handle(), 0) }, WAIT_TIMEOUT);
    drop(other);
    // Windows can report a zero exit code for a kill on job close.
    assert_eq!(unsafe { WaitForSingleObject(independent.as_raw_handle(), 5000) }, WAIT_OBJECT_0);
}

fn partial(pid: u32) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("drawer-process-test-{pid}.part"))
}

#[test]
fn cancel_releases_exclusive_output_for_the_callers_cleanup() {
    let stop = Cell::new(false);
    let mut path = None;
    let result = helper("partial").on_line(Stream::Stdout, |line| {
        if let Some(pid) = line.strip_prefix("partial=") {
            path = Some(partial(pid.parse().unwrap()));
            stop.set(true);
        }
        Continue(())
    }).run(&|| stop.get());
    let path = path.unwrap();
    let contents = std::fs::read(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    assert!(matches!(result, Err(HelperError::Canceled)));
    assert_eq!(contents, b"unfinished");
}

#[test]
fn timeout_reaps_a_silent_child() {
    let child = Cell::new(None);
    let result = helper("silent").timeout(Duration::from_secs(1)).on_spawn(&|c| child.set(Some(observe(c.id())))).run(&|| false);
    assert!(matches!(result, Err(HelperError::TooLong)));
    ended(child.take().unwrap());
}

#[test]
fn stopping_from_a_line_is_distinct_from_cancellation() {
    let mut child = None;
    let result = helper("block").on_line(Stream::Stderr, |line| {
        child = Some(observe(line.parse().unwrap()));
        Break(())
    }).run(&|| false);
    assert!(matches!(result, Err(HelperError::Stopped)));
    ended(child.unwrap());
}

#[test]
fn both_pipes_can_overflow_their_buffers() {
    let output = helper("both").run(&|| false).unwrap();
    assert!(output.status.success());
    assert!(output.stdout.ends_with(&vec![b'o'; 512 * 1024]));
    assert_eq!(output.stderr, vec![b'e'; 512 * 1024]);
}

#[test]
fn raw_output_and_nonzero_status_survive_line_decoding() {
    let mut lines = Vec::new();
    let output = helper("bytes").on_line(Stream::Stderr, |line| {
        lines.push(line.to_owned());
        Continue(())
    }).run(&|| false).unwrap();
    assert_eq!(output.status.code(), Some(3));
    assert!(output.stdout.ends_with(BINARY));
    assert_eq!(output.stderr, b"first\r\n\nbad \xff\nlast");
    assert_eq!(lines, ["first", "", "bad \u{fffd}", "last"]);
}

#[test]
fn line_boundaries_and_utf8_can_cross_reads() {
    let mut lines = Vec::new();
    let mut capture = Capture::new(Some(Box::new(|line| {
        lines.push(line.to_owned());
        Continue(())
    })));
    for chunk in [b"one\r".as_slice(), b"\n\xd7", b"\x90\n", b""] {
        capture.push(chunk).unwrap();
    }
    drop(capture);
    assert_eq!(lines, ["one", "\u{5d0}"]);
}
