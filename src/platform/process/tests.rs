use super::*;
use std::cell::Cell;
use std::io::Write;
use std::ops::ControlFlow::{Break, Continue};
use std::os::windows::fs::OpenOptionsExt;
use windows_sys::Win32::Foundation::{DuplicateHandle, DUPLICATE_SAME_ACCESS, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::System::Threading::{CreateEventW, GetCurrentProcess, OpenProcess, WaitForSingleObject, PROCESS_DUP_HANDLE, PROCESS_SYNCHRONIZE};

const MODE: &str = "DRAWER_PROCESS_TEST_MODE";
// Only a failing test waits this long, so it leaves room for a busy machine.
const LIMIT: Duration = Duration::from_secs(30);
// How long blocking fixtures live. Returning well before that shows
// that nothing waited for them, however slowly the machine is running.
const FIXTURE_LIFE: Duration = Duration::from_secs(90);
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
        "tree" | "partial-shim" => {
            // Immediately inherit the two pipes, just as a shim's child can.
            let mut next = command(if mode == "tree" { "block" } else { "partial" }).spawn().unwrap();
            next.wait().unwrap();
        }
        "share-writer" => {
            // Reproduce a leaked inherited writer without racing another spawn.
            let pid = std::env::var("DRAWER_TEST_HOLDER").unwrap().parse().unwrap();
            let holder = unsafe { OpenProcess(PROCESS_DUP_HANDLE, 0, pid) };
            assert!(!holder.is_null());
            let holder = unsafe { OwnedHandle::from_raw_handle(holder) };
            let mut writer = std::ptr::null_mut();
            let ok = unsafe {
                DuplicateHandle(GetCurrentProcess(), io::stderr().as_raw_handle(), holder.as_raw_handle(),
                    &mut writer, 0, 0, DUPLICATE_SAME_ACCESS)
            };
            assert_ne!(ok, 0);
            println!("\nshared");
            io::stdout().flush().unwrap();
            thread::sleep(FIXTURE_LIFE);
        }
        "block" => {
            eprintln!("{}", std::process::id());
            thread::sleep(FIXTURE_LIFE);
        }
        "silent" => thread::sleep(FIXTURE_LIFE),
        "partial" => {
            let mut file = std::fs::OpenOptions::new().write(true).create_new(true).share_mode(0).open(partial(std::process::id())).unwrap();
            file.write_all(b"unfinished").unwrap();
            println!("\npartial={}", std::process::id());
            io::stdout().flush().unwrap();
            thread::sleep(FIXTURE_LIFE);
        }
        "both" => {
            let err = thread::spawn(|| io::stderr().write_all(&vec![b'e'; 512 * 1024]).unwrap());
            io::stdout().write_all(&vec![b'o'; 512 * 1024]).unwrap();
            err.join().unwrap();
        }
        "flood" => {
            let mut err = io::stderr();
            for _ in 0..3 * TEXT_LIMIT / 4096 {
                err.write_all(&[b'e'; 4096]).unwrap();
            }
            err.write_all(b"\nthe reason").unwrap();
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
    assert_eq!(unsafe { WaitForSingleObject(process.as_raw_handle(), LIMIT.as_millis() as u32) }, WAIT_OBJECT_0);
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
    assert_eq!(unsafe { WaitForSingleObject(independent.as_raw_handle(), LIMIT.as_millis() as u32) }, WAIT_OBJECT_0);
}

fn partial(pid: u32) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("drawer-process-test-{pid}.part"))
}

#[test]
fn cancel_releases_exclusive_output_for_the_callers_cleanup() {
    for mode in ["partial", "partial-shim"] {
        let stop = Cell::new(false);
        let mut path = None;
        let result = helper(mode).on_line(Stream::Stdout, |line| {
            if let Some(pid) = line.strip_prefix("partial=") {
                path = Some(partial(pid.parse().unwrap()));
                stop.set(true);
            }
            Continue(())
        }).run(&|| stop.get());
        let path = path.unwrap();
        assert!(matches!(result, Err(HelperError::Canceled)));
        // On a busy PC the end of a program takes longer than `CLEANUP_TIMEOUT`,
        // but it never holds its file for the rest of its life.
        let until = Instant::now() + LIMIT;
        let contents = loop {
            match std::fs::read(&path) {
                Ok(contents) => break contents,
                Err(e) => assert!(Instant::now() < until, "{e}"),
            }
            thread::sleep(Duration::from_millis(5));
        };
        std::fs::remove_file(path).unwrap();
        assert_eq!(contents, b"unfinished");
    }
}

#[test]
fn timeout_and_cancel_do_not_wait_for_a_writer_outside_the_job() {
    // Starting the child counts toward the timeout, so leave time for that.
    let timeout = Duration::from_secs(5);
    let margin = CLEANUP_TIMEOUT + Duration::from_secs(8);
    assert!(timeout + margin < FIXTURE_LIFE / 3);
    for cancel in [false, true] {
        let outside = Job::new().unwrap();
        let holder = outside.spawn(&mut command("silent"), &|| false, |_| {}).unwrap();
        let mut child = command("share-writer");
        child.env("DRAWER_TEST_HOLDER", holder.id().to_string());
        let shared = Cell::new(None);
        let start = Instant::now();
        let result = Helper::from_command(child).timeout(if cancel { LIMIT } else { timeout }).on_line(Stream::Stdout, |line| {
            if line == "shared" {
                shared.set(Some(Instant::now()));
            }
            Continue(())
        }).run(&|| cancel && shared.get().is_some());
        let end = Instant::now();
        let shared = shared.get().expect("the writer was never shared");
        let due = if cancel {
            assert!(matches!(result, Err(HelperError::Canceled)), "{result:?}");
            shared
        } else {
            assert!(matches!(result, Err(HelperError::TooLong)), "{result:?}");
            assert!(end >= start + timeout);
            start + timeout
        };
        assert!(end < due + margin, "returned {:?} late", end - due);
        // It had the pipe open all along, so the reader never saw its end.
        assert_eq!(unsafe { WaitForSingleObject(holder.as_raw_handle(), 0) }, WAIT_TIMEOUT);
    }
}

#[test]
fn a_reader_blocked_on_a_full_channel_ends_with_the_receiver() {
    let (tx, rx) = sync_channel(1);
    let reader = thread::spawn(move || drain(io::repeat(b'x'), Stream::Stdout, tx));
    assert!(rx.recv().unwrap().1.is_ok());
    drop(rx);
    let until = Instant::now() + LIMIT;
    while !reader.is_finished() {
        assert!(Instant::now() < until);
        thread::sleep(Duration::from_millis(5));
    }
    reader.join().unwrap();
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
fn endless_errors_keep_only_their_end() {
    let output = helper("flood").run(&|| false).unwrap();
    assert!(output.status.success());
    assert_eq!(output.stderr.len(), TEXT_LIMIT);
    assert!(output.stderr.ends_with(b"e\nthe reason"));
}

#[test]
fn kept_output_is_bounded_while_it_arrives() {
    let mut errors = Capture::new(Stream::Stderr, None);
    assert_eq!(errors.limit, TEXT_LIMIT);
    errors.limit = 10;
    for chunk in b"0123456789".repeat(20).chunks(7) {
        errors.push(chunk).unwrap();
        assert!(errors.bytes.len() <= 20);
    }
    errors.push(b"").unwrap();
    assert_eq!(errors.bytes, b"0123456789");

    // Data is never cut without saying so.
    let mut data = Capture::new(Stream::Stdout, None);
    assert_eq!(data.limit, DATA_LIMIT);
    data.limit = 10;
    data.push(b"0123456789").unwrap();
    data.push(b"").unwrap();
    assert_eq!(data.bytes, b"0123456789");
    assert!(matches!(data.push(b"x"), Err(HelperError::Failed(_))));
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
    let mut capture = Capture::new(Stream::Stdout, Some(Box::new(|line| {
        lines.push(line.to_owned());
        Continue(())
    })));
    for chunk in [b"one\r".as_slice(), b"\n\xd7", b"\x90\n", b""] {
        capture.push(chunk).unwrap();
    }
    drop(capture);
    assert_eq!(lines, ["one", "\u{5d0}"]);
}

#[test]
fn callbacks_continue_after_the_capture_limit() {
    let mut lengths = Vec::new();
    let mut capture = Capture::new(Stream::Stdout, Some(Box::new(|line| {
        lengths.push(line.len());
        Continue(())
    })));
    capture.push(&vec![b'x'; TEXT_LIMIT]).unwrap();
    capture.push(b"more").unwrap();
    assert_eq!(capture.line.len(), TEXT_LIMIT);
    capture.push(b"\nnext\r").unwrap();
    capture.push(b"\nlast").unwrap();
    capture.push(b"").unwrap();
    assert_eq!(capture.bytes.len(), TEXT_LIMIT);
    assert!(capture.bytes.ends_with(b"xmore\nnext\r\nlast"));
    drop(capture);
    assert_eq!(lengths, [TEXT_LIMIT, 4, 4]);
}
