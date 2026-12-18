use std::io::{BufRead, BufReader, Read, Write};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::Duration;

/// The longest a single browser command may take; `wait_for` is capped below it.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(45);

/// A turn's private socket to its thread's browser, removed when the turn ends.
pub struct Bridge {
    directory: tempfile::TempDir,
    stop: Arc<AtomicBool>,
}
impl Bridge {
    pub fn path(&self) -> std::path::PathBuf {
        self.directory.path().join("browser.sock")
    }
    pub fn start(thread: u64) -> std::io::Result<Self> {
        use std::os::unix::{fs::PermissionsExt, net::UnixListener};
        let directory = tempfile::tempdir()?;
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700))?;
        let listener = UnixListener::bind(directory.path().join("browser.sock"))?;
        listener.set_nonblocking(true)?;
        let stop = Arc::new(AtomicBool::new(false));
        let done = stop.clone();
        std::thread::spawn(move || {
            while !done.load(Ordering::Relaxed) {
                let Ok((mut stream, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                };
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                let mut request = String::new();
                if BufReader::new((&stream).take(65537))
                    .read_line(&mut request)
                    .is_err()
                    || request.len() > 65536
                {
                    continue;
                }
                // The native side replies with one line of JSON.
                #[cfg(target_os = "macos")]
                let result = execute(thread, &request);
                #[cfg(target_os = "linux")]
                let result = super::linux::execute(thread, &request, &done, COMMAND_TIMEOUT);
                let _ = writeln!(stream, "{result}");
            }
        });
        Ok(Self { directory, stop })
    }
}
impl Drop for Bridge {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[cfg(target_os = "macos")]
fn execute(thread: u64, request: &str) -> String {
    use std::ffi::{c_char, c_void, CStr};
    unsafe extern "C" {
        fn kiln_browser_command(
            thread: u64,
            request: *const u8,
            len: usize,
            context: *mut c_void,
            callback: unsafe extern "C" fn(*mut c_void, *const c_char),
        );
    }
    unsafe extern "C" fn complete(context: *mut c_void, result: *const c_char) {
        let sender = unsafe { Box::from_raw(context.cast::<std::sync::mpsc::Sender<String>>()) };
        let result = unsafe { CStr::from_ptr(result) }
            .to_string_lossy()
            .into_owned();
        let _ = sender.send(result);
    }
    let (sender, receiver) = std::sync::mpsc::channel();
    unsafe {
        kiln_browser_command(
            thread,
            request.as_ptr(),
            request.len(),
            Box::into_raw(Box::new(sender)).cast(),
            complete,
        );
    }
    receiver
        .recv_timeout(COMMAND_TIMEOUT)
        .unwrap_or_else(|_| r#"{"error":"Browser command timed out."}"#.into())
}
