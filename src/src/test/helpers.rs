use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::Mutex;

/// Global lock for tests that mutate process-wide environment variables or cwd.
pub static ENV_LOCK: Mutex<()> = Mutex::new(());

/// Acquires `ENV_LOCK` (recovering from poison) and ensures XDG dirs point to
/// a writable temp directory before `Config::get()` is initialized.
pub fn lock_env() -> std::sync::MutexGuard<'static, ()> {
    let guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        if std::env::var_os("XDG_CONFIG_HOME").is_none() {
            let cfg = unique_temp_dir("xdg_cfg");
            std::env::set_var("XDG_CONFIG_HOME", cfg);
        }
        if std::env::var_os("XDG_CACHE_HOME").is_none() {
            let cache = unique_temp_dir("xdg_cache");
            std::env::set_var("XDG_CACHE_HOME", cache);
        }
        let _ = crate::internal::config::Config::get();
    });
    guard
}

/// Creates a unique temporary directory for a test and returns its path.
pub fn unique_temp_dir(prefix: &str) -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let id = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let pid = std::process::id();
    let dir = std::env::temp_dir().join(format!("epsilon_test_{prefix}_{pid}_{id}"));
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Manages a temporary directory of mock executables prepended to `PATH`.
pub struct MockBin {
    pub dir: PathBuf,
    old_path: Option<String>,
}

impl MockBin {
    pub fn new(prefix: &str) -> Self {
        let dir = unique_temp_dir(prefix);
        let old_path = std::env::var("PATH").ok();
        let new_path = match &old_path {
            Some(p) => format!("{}:{p}", dir.display()),
            None => dir.display().to_string(),
        };
        std::env::set_var("PATH", new_path);
        // Always provide a passthrough `sudo` mock so `.elevated()` invokes our mock binaries.
        let mock = Self { dir, old_path };
        mock.add_script("sudo", "#!/bin/sh\nif [ \"$1\" = \"-E\" ]; then shift; fi\nexec \"$@\"\n");
        mock
    }

    pub fn add_script(&self, name: &str, body: &str) -> PathBuf {
        let path = self.dir.join(name);
        fs::write(&path, body).unwrap();
        let mut perms = fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&path, perms).unwrap();
        path
    }

    pub fn path_str(&self) -> String {
        match &self.old_path {
            Some(p) => format!("{}:{p}", self.dir.display()),
            None => self.dir.display().to_string(),
        }
    }
}

impl Drop for MockBin {
    fn drop(&mut self) {
        match &self.old_path {
            Some(p) => std::env::set_var("PATH", p),
            None => std::env::remove_var("PATH"),
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// Runs a specific unit test function in a fresh subprocess of the test binary
/// with extra environment variables, allowing testing of `std::process::exit`,
/// `lazy_static!` overrides, and `main()` without terminating the test runner.
///
/// `llvm-cov` merges `.profraw` files produced by child processes automatically
/// when `LLVM_PROFILE_FILE` contains `%p`.
pub fn run_subprocess_test(test_name: &str, envs: &[(&str, &str)]) -> Output {
    let exe = std::env::current_exe().unwrap();
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("--exact").arg(test_name).arg("--nocapture");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().unwrap()
}

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// Helper to remove a directory tree ignoring errors during cleanup.
pub fn cleanup_dir(path: &Path) {
    let _ = fs::remove_dir_all(path);
}

/// Starts a local HTTP/1.1 mock server on 127.0.0.1:0.
/// `handler` receives the raw HTTP request string and returns `(status_line, json_body)`.
pub async fn start_mock_http_server<F>(handler: F) -> (String, tokio::task::JoinHandle<()>)
where
    F: Fn(String) -> (String, String) + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{addr}");
    let handler = std::sync::Arc::new(handler);

    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let h = handler.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 65536];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let (status, body) = h(req);
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(resp.as_bytes()).await;
            });
        }
    });

    (url, handle)
}

/// Spawns a specific unit test in a subprocess attached to a real pseudo-terminal (PTY),
/// writes `input` to the PTY master, and waits for the child to exit.
pub fn run_pty_subprocess_test(test_name: &str, envs: &[(&str, &str)], input: &[u8]) -> Output {
    use std::io::Write;
    use std::os::unix::io::FromRawFd;
    use std::os::unix::process::CommandExt;

    let mut master: libc::c_int = 0;
    let mut slave: libc::c_int = 0;
    let rc = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(rc, 0, "openpty failed");

    let exe = std::env::current_exe().unwrap();
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("--exact").arg(test_name).arg("--nocapture");
    for (k, v) in envs {
        cmd.env(k, v);
    }

    unsafe {
        cmd.pre_exec(move || {
            libc::close(master);
            libc::setsid();
            libc::ioctl(slave, libc::TIOCSCTTY as _, 0);
            libc::dup2(slave, libc::STDIN_FILENO);
            libc::dup2(slave, libc::STDOUT_FILENO);
            libc::dup2(slave, libc::STDERR_FILENO);
            if slave > 2 {
                libc::close(slave);
            }
            Ok(())
        });
    }

    let mut child = cmd.spawn().unwrap();
    unsafe { libc::close(slave); }

    let master_file = unsafe { fs::File::from_raw_fd(master) };
    let mut writer = master_file.try_clone().unwrap();
    let input_owned = input.to_vec();
    let writer_handle = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(120));
        for &b in &input_owned {
            if writer.write_all(&[b]).is_err() {
                break;
            }
            let _ = writer.flush();
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    });

    // Drain master so child doesn't block on PTY output buffer
    let mut reader = master_file;
    let mut out_buf = Vec::new();
    let _ = std::io::Read::read_to_end(&mut reader, &mut out_buf);
    let status = child.wait().unwrap();
    let _ = writer_handle.join();

    Output {
        status,
        stdout: out_buf,
        stderr: Vec::new(),
    }
}

