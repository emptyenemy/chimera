//! Exercise the real interactive client on a private terminal, even in headless CI.
#![cfg(unix)]

use std::{
    fs::{self, File},
    io::{self, Read, Write},
    mem::MaybeUninit,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::process::CommandExt,
    },
    path::Path,
    process::{Child, Command, Stdio},
    ptr, thread,
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(15);

fn binary(root: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_chimera"));
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", root)
        .env("XDG_CONFIG_HOME", root)
        .env("XDG_CACHE_HOME", root)
        .env("XDG_DATA_HOME", root)
        .env("XDG_RUNTIME_DIR", root)
        .env("TMPDIR", root)
        .env("CHIMERA_ROOT", root)
        .env("CHIMERA_DATA", root.join("data"))
        .env("TERM", "xterm-256color")
        .current_dir(root)
        .arg("--root")
        .arg(root)
        .arg("--lang=en")
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    cmd
}

struct Process(Child);
impl Process {
    fn wait(mut self) -> io::Result<bool> {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some(status) = self.0.try_wait()? {
                return Ok(status.success());
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "child did not exit",
                ));
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn check(ret: libc::c_int) -> io::Result<()> {
    if ret < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn pty() -> io::Result<(File, File)> {
    let (mut master, mut slave) = (-1, -1);
    // SAFETY: openpty fills both descriptors on success. Each is owned once.
    let pair = unsafe {
        check(libc::openpty(
            &mut master,
            &mut slave,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        ))?;
        (File::from_raw_fd(master), File::from_raw_fd(slave))
    };
    for file in [&pair.0, &pair.1] {
        // SAFETY: both descriptors remain open for the duration of fcntl.
        check(unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) })?;
    }
    Ok(pair)
}

fn resize(tty: &File, cols: u16, rows: u16) -> io::Result<()> {
    let size = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: TIOCSWINSZ reads the supplied winsize only during the call.
    check(unsafe { libc::ioctl(tty.as_raw_fd(), libc::TIOCSWINSZ, &size) })
}

fn settings(tty: &File) -> io::Result<libc::termios> {
    let mut value = MaybeUninit::uninit();
    // SAFETY: tcgetattr initializes the structure before returning success.
    unsafe {
        check(libc::tcgetattr(tty.as_raw_fd(), value.as_mut_ptr()))?;
        Ok(value.assume_init())
    }
}

fn expect(master: &mut File, markers: &[&str]) -> io::Result<()> {
    let deadline = Instant::now() + TIMEOUT;
    let mut poll = libc::pollfd {
        fd: master.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let mut output = Vec::new();
    let mut buf = [0; 4096];
    while Instant::now() < deadline {
        // SAFETY: poll references a single live file descriptor and pollfd.
        let ready = unsafe { libc::poll(&mut poll, 1, 200) };
        if ready == 0 {
            continue;
        }
        check(ready)?;
        let n = master.read(&mut buf)?;
        assert_ne!(n, 0, "unexpected PTY EOF");
        output.extend_from_slice(&buf[..n]);
        let text = String::from_utf8_lossy(&output);
        if markers.iter().all(|m| text.contains(m)) {
            return Ok(());
        }
        assert!(
            output.len() < 1024 * 1024,
            "unbounded output waiting for {markers:?}"
        );
    }
    panic!("timed out waiting for {markers:?}");
}

#[test]
fn ssh_terminal_navigation_resize_and_exit() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    fs::write(root.join("config.json"), r#"{"update_check":false}"#)?;
    fs::create_dir(root.join("lists"))?;
    fs::write(root.join("lists/pty-fixture.txt"), "test.example\n")?;

    // Start the backend ourselves so the TUI cannot leave an auto-started
    // process behind. Only the test's own child handles are used for cleanup.
    let mut owner = Process(binary(root).arg("--headless").spawn()?);
    let deadline = Instant::now() + TIMEOUT;
    while !root.join("data/control.json").is_file()
        || !Process(binary(root).args(["status", "--json"]).spawn()?).wait()?
    {
        assert!(
            Instant::now() < deadline && owner.0.try_wait()?.is_none(),
            "no private backend"
        );
        thread::sleep(Duration::from_millis(50));
    }

    for exit_key in [b'q', 0x03] {
        exercise_client(root, exit_key)?;
        assert!(owner.0.try_wait()?.is_none());
    }
    assert!(Process(binary(root).arg("stop").spawn()?).wait()?);
    assert!(owner.wait()?);
    assert!(!root.join("data/control.json").exists());
    Ok(())
}

fn exercise_client(root: &Path, exit_key: u8) -> io::Result<()> {
    let (mut master, slave) = pty().expect("allocate private PTY");
    resize(&slave, 100, 34).expect("set initial size");
    let saved = settings(&slave).expect("read initial termios");
    let mut cmd = binary(root);
    cmd.arg("tui")
        .env("SSH_CONNECTION", "192.0.2.1 1024 192.0.2.2 22")
        .stdin(slave.try_clone()?)
        .stdout(slave.try_clone()?)
        .stderr(slave.try_clone()?);
    // Isolate /dev/tty from the caller. Darwin revokes a controlling PTY
    // when its session leader exits, before the parent can inspect termios.
    // Keep the slave open as stdio and deliver the resize notification below.
    // SAFETY: setsid does not allocate or acquire locks after fork.
    unsafe {
        cmd.pre_exec(|| check(libc::setsid()));
    }
    let app = Process(cmd.spawn().expect("start TUI on private PTY"));
    expect(
        &mut master,
        &[
            "\x1b[?1049h",
            "\x1b[?2004h",
            "Overview",
            "connected to Chimera",
        ],
    )?;
    assert_eq!(
        settings(&slave).expect("read raw-mode termios").c_lflag & (libc::ECHO | libc::ICANON),
        0
    );

    master.write_all(b"\x1b[B\x1b[B\r")?;
    expect(&mut master, &["pty-fixture"])?;
    resize(&slave, 48, 14).expect("resize private terminal");
    // SAFETY: only signal our unreaped child. No foreground process group
    // is attached to this PTY, so the kernel does not send SIGWINCH for us.
    check(unsafe { libc::kill(app.0.id().try_into().unwrap(), libc::SIGWINCH) })?;
    expect(&mut master, &["\x1b[14;", "pty-fixture"])?;
    master.write_all(b"\x1b[D")?;
    expect(&mut master, &["Overview"])?;
    master.write_all(b"\x1b[A\x1b[C")?;
    expect(&mut master, &["Strategies", "Search"])?;

    master.write_all(&[exit_key])?;
    expect(&mut master, &["\x1b[?2004l", "\x1b[?25h", "\x1b[?1049l"])?;
    assert!(app.wait()?);
    let restored = settings(&slave).expect("read restored termios after TUI exit");
    assert_eq!(restored.c_lflag, saved.c_lflag);
    assert_eq!(restored.c_iflag, saved.c_iflag);
    assert_eq!(restored.c_oflag, saved.c_oflag);
    assert_eq!(restored.c_cflag, saved.c_cflag);
    assert_eq!(restored.c_cc, saved.c_cc);
    Ok(())
}
