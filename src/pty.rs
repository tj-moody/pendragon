use anyhow::Result;
use std::process::ExitStatus;

#[derive(Default)]
struct AltScreenFilter {
    state: FilterState,
    out: Vec<u8>,
}

#[derive(Default)]
enum FilterState {
    #[default]
    Normal,
    Esc,
    CsiStart,
    DecPrivate(Vec<u8>),
}

impl AltScreenFilter {
    fn push(&mut self, input: &[u8]) -> &[u8] {
        self.out.clear();
        for &byte in input {
            self.step(byte);
        }
        &self.out
    }

    fn finish(&mut self) -> &[u8] {
        self.out.clear();
        let state = std::mem::take(&mut self.state);
        match state {
            FilterState::Normal => {}
            FilterState::Esc => self.out.push(0x1b),
            FilterState::CsiStart => self.out.extend_from_slice(b"\x1b["),
            FilterState::DecPrivate(buf) => {
                self.out.extend_from_slice(b"\x1b[?");
                self.out.extend_from_slice(&buf);
            }
        }
        &self.out
    }

    fn step(&mut self, byte: u8) {
        let state = std::mem::take(&mut self.state);
        match state {
            FilterState::Normal => {
                if byte == 0x1b {
                    self.state = FilterState::Esc;
                } else {
                    self.out.push(byte);
                }
            }
            FilterState::Esc => {
                if byte == b'[' {
                    self.state = FilterState::CsiStart;
                } else {
                    self.out.push(0x1b);
                    self.step(byte);
                }
            }
            FilterState::CsiStart => {
                if byte == b'?' {
                    self.state = FilterState::DecPrivate(Vec::new());
                } else {
                    self.out.extend_from_slice(b"\x1b[");
                    self.step(byte);
                }
            }
            FilterState::DecPrivate(mut buf) => {
                if (byte.is_ascii_digit() || byte == b';') && buf.len() < 32 {
                    buf.push(byte);
                    self.state = FilterState::DecPrivate(buf);
                } else if byte == b'l' && !buf.is_empty() {
                    emit_filtered_dec_reset(&buf, &mut self.out);
                } else {
                    self.out.extend_from_slice(b"\x1b[?");
                    self.out.extend_from_slice(&buf);
                    self.step(byte);
                }
            }
        }
    }
}

fn emit_filtered_dec_reset(params: &[u8], out: &mut Vec<u8>) {
    let mut kept = Vec::new();
    let mut stripped = false;
    for part in params.split(|&b| b == b';') {
        if matches!(part, b"47" | b"1047" | b"1049") {
            stripped = true;
        } else {
            kept.push(part);
        }
    }
    if !stripped {
        out.extend_from_slice(b"\x1b[?");
        out.extend_from_slice(params);
        out.push(b'l');
    } else if !kept.is_empty() {
        out.extend_from_slice(b"\x1b[?");
        for (index, part) in kept.iter().enumerate() {
            if index > 0 {
                out.push(b';');
            }
            out.extend_from_slice(part);
        }
        out.push(b'l');
    }
}

pub fn attach(address: &str) -> Result<ExitStatus> {
    platform::attach(address)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod platform {
    use super::AltScreenFilter;
    use anyhow::{Context, Result};
    use std::{
        ffi::{c_char, c_int, c_short, c_ulong, c_ushort, c_void},
        io::{self, Write},
        os::{
            fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
            unix::process::CommandExt,
        },
        process::{Command, ExitStatus, Stdio},
        ptr,
    };

    const STDIN_FILENO: c_int = 0;
    const POLLIN: c_short = 0x0001;
    const POLLERR: c_short = 0x0008;
    const POLLHUP: c_short = 0x0010;
    const POLLNVAL: c_short = 0x0020;
    const F_SETFD: c_int = 2;
    const FD_CLOEXEC: c_int = 1;
    const EINTR: i32 = 4;
    const EIO: i32 = 5;

    #[cfg(target_os = "macos")]
    const TIOCGWINSZ: c_ulong = 0x4008_7468;
    #[cfg(target_os = "macos")]
    const TIOCSWINSZ: c_ulong = 0x8008_7467;
    #[cfg(target_os = "macos")]
    const TIOCSCTTY: c_ulong = 0x2000_7461;

    #[cfg(target_os = "linux")]
    const TIOCGWINSZ: c_ulong = 0x5413;
    #[cfg(target_os = "linux")]
    const TIOCSWINSZ: c_ulong = 0x5414;
    #[cfg(target_os = "linux")]
    const TIOCSCTTY: c_ulong = 0x540E;

    #[repr(C)]
    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    struct Winsize {
        ws_row: c_ushort,
        ws_col: c_ushort,
        ws_xpixel: c_ushort,
        ws_ypixel: c_ushort,
    }

    #[repr(C)]
    struct Pollfd {
        fd: c_int,
        events: c_short,
        revents: c_short,
    }

    unsafe extern "C" {
        fn openpty(
            amaster: *mut c_int,
            aslave: *mut c_int,
            name: *mut c_char,
            termp: *const c_void,
            winp: *const Winsize,
        ) -> c_int;
        fn setsid() -> c_int;
        fn fcntl(fd: c_int, cmd: c_int, ...) -> c_int;
        fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
        fn poll(fds: *mut Pollfd, nfds: c_ulong, timeout: c_int) -> c_int;
        fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize;
        fn write(fd: c_int, buf: *const c_void, count: usize) -> isize;
    }

    pub fn attach(address: &str) -> Result<ExitStatus> {
        let mut cmd = Command::new("hc");
        cmd.args(["attach", address]);
        let mut stdout = io::stdout().lock();
        run_in_pty(cmd, &mut stdout)
    }

    pub(super) fn run_in_pty(mut cmd: Command, sink: &mut impl Write) -> Result<ExitStatus> {
        let mut last_size = terminal_winsize(STDIN_FILENO).unwrap_or(Winsize {
            ws_row: 24,
            ws_col: 80,
            ws_xpixel: 0,
            ws_ypixel: 0,
        });
        let (master, slave) = create_pty(&last_size)?;
        let slave_stdout = slave.try_clone()?;
        let slave_stderr = slave.try_clone()?;
        cmd.stdin(Stdio::from(slave))
            .stdout(Stdio::from(slave_stdout))
            .stderr(Stdio::from(slave_stderr));
        // SAFETY: pre_exec runs in the forked child after std duplicates the
        // slave PTY onto fd 0/1/2 and before exec.
        unsafe {
            cmd.pre_exec(|| {
                if setsid() == -1 {
                    return Err(io::Error::last_os_error());
                }
                if ioctl(STDIN_FILENO, TIOCSCTTY, 0 as c_int) == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = cmd.spawn().context("Cannot attach")?;
        drop(cmd);

        let master_fd = master.as_raw_fd();
        let mut filter = AltScreenFilter::default();
        let mut watch_stdin = true;
        let mut buf = [0u8; 8192];

        loop {
            if let Some(size) = terminal_winsize(STDIN_FILENO)
                && size != last_size
            {
                last_size = size;
                set_winsize(master_fd, &size);
            }

            let mut fds = [
                Pollfd {
                    fd: STDIN_FILENO,
                    events: POLLIN,
                    revents: 0,
                },
                Pollfd {
                    fd: master_fd,
                    events: POLLIN,
                    revents: 0,
                },
            ];
            let (slice, master_idx) = if watch_stdin {
                (&mut fds[..], 1)
            } else {
                (&mut fds[1..], 0)
            };
            let ready = unsafe { poll(slice.as_mut_ptr(), slice.len() as c_ulong, 100) };
            if ready < 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(EINTR) {
                    continue;
                }
                break;
            }
            if ready == 0 {
                continue;
            }

            if watch_stdin && slice[0].revents & (POLLIN | POLLHUP | POLLERR | POLLNVAL) != 0 {
                if slice[0].revents & (POLLERR | POLLNVAL) != 0 {
                    watch_stdin = false;
                } else {
                    match read_fd(STDIN_FILENO, &mut buf) {
                        Ok(0) => watch_stdin = false,
                        Ok(n) => {
                            if write_all_fd(master_fd, &buf[..n]).is_err() {
                                watch_stdin = false;
                            }
                        }
                        Err(err) if err.raw_os_error() == Some(EINTR) => {}
                        Err(_) => watch_stdin = false,
                    }
                }
            }

            if slice[master_idx].revents & (POLLIN | POLLHUP | POLLERR) != 0 {
                match read_fd(master_fd, &mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let filtered = filter.push(&buf[..n]);
                        if !filtered.is_empty() {
                            sink.write_all(filtered)?;
                            sink.flush()?;
                        }
                    }
                    Err(err) if err.raw_os_error() == Some(EINTR) => continue,
                    Err(err) if err.raw_os_error() == Some(EIO) => break,
                    Err(err) => return Err(err.into()),
                }
            }
        }

        let tail = filter.finish();
        if !tail.is_empty() {
            sink.write_all(tail)?;
            sink.flush()?;
        }
        Ok(child.wait()?)
    }

    fn create_pty(size: &Winsize) -> Result<(OwnedFd, OwnedFd)> {
        let mut master: c_int = -1;
        let mut slave: c_int = -1;
        if unsafe { openpty(&mut master, &mut slave, ptr::null_mut(), ptr::null(), size) } == -1 {
            return Err(io::Error::last_os_error()).context("Cannot open attach terminal");
        }
        let master = unsafe { OwnedFd::from_raw_fd(master) };
        let slave = unsafe { OwnedFd::from_raw_fd(slave) };
        let _ = unsafe { fcntl(master.as_raw_fd(), F_SETFD, FD_CLOEXEC) };
        Ok((master, slave))
    }

    fn terminal_winsize(fd: RawFd) -> Option<Winsize> {
        let mut size = Winsize::default();
        if unsafe { ioctl(fd, TIOCGWINSZ, &mut size) } == 0 && size.ws_row > 0 && size.ws_col > 0 {
            Some(size)
        } else {
            None
        }
    }

    fn set_winsize(fd: RawFd, size: &Winsize) {
        let _ = unsafe { ioctl(fd, TIOCSWINSZ, size) };
    }

    fn read_fd(fd: RawFd, buf: &mut [u8]) -> io::Result<usize> {
        let n = unsafe { read(fd, buf.as_mut_ptr().cast::<c_void>(), buf.len()) };
        if n < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(n as usize)
        }
    }

    fn write_all_fd(fd: RawFd, mut data: &[u8]) -> io::Result<()> {
        while !data.is_empty() {
            let n = unsafe { write(fd, data.as_ptr().cast::<c_void>(), data.len()) };
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(EINTR) {
                    continue;
                }
                return Err(err);
            }
            data = &data[n as usize..];
        }
        Ok(())
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod platform {
    use anyhow::Result;
    use std::process::{Command, ExitStatus};

    pub fn attach(address: &str) -> Result<ExitStatus> {
        Ok(Command::new("hc").args(["attach", address]).status()?)
    }
}

#[cfg(test)]
mod tests {
    use super::AltScreenFilter;

    #[test]
    fn strips_leave_alt_screen_sequences_across_chunk_boundaries() {
        let mut filter = AltScreenFilter::default();
        let input = b"before\x1b[?1049l\n[detached from t2d]\n\x1b[?25h\x1b[?1049;25l";
        let mut out = Vec::new();
        for chunk in input.chunks(3) {
            out.extend_from_slice(filter.push(chunk));
        }
        out.extend_from_slice(filter.finish());
        assert_eq!(out, b"before\n[detached from t2d]\n\x1b[?25h\x1b[?25l");
    }

    #[test]
    fn preserves_enter_alt_screen_and_other_escapes() {
        let mut filter = AltScreenFilter::default();
        let input = b"\x1b[?1049h\x1b[32mhello\x1b[0m\x1b]0;title\x1b\\\x1b";
        let mut out = Vec::new();
        out.extend_from_slice(filter.push(input));
        out.extend_from_slice(filter.finish());
        assert_eq!(out, input);
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn run_in_pty_strips_leave_alt_screen_from_child_output() -> anyhow::Result<()> {
        let mut cmd = std::process::Command::new("/bin/sh");
        cmd.args(["-c", r#"printf '\033[?1049l[detached from t2d]\n'"#]);
        let mut captured = Vec::new();
        let status = super::platform::run_in_pty(cmd, &mut captured)?;
        assert!(status.success());
        let text = String::from_utf8_lossy(&captured);
        assert!(!text.contains("\x1b[?1049l"));
        assert!(text.contains("[detached from t2d]"));
        Ok(())
    }
}
