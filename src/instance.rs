//! One mdview process serves every window. The first to start claims a named pipe; later
//! launches hand their request to it over the pipe and exit, which skips starting a web
//! view of their own.
//!
//! A request is one line. The listener answers with one byte once the request is certain to
//! be handled; a launcher that gets no answer starts over (the listener was shutting down).

use std::fs::File;
use std::io::{Read, Write};
use std::mem::ManuallyDrop;
use std::os::windows::io::FromRawHandle;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
use windows::core::HSTRING;

/// Per user and per desktop session.
fn pipe_name() -> String {
    let var = |name| std::env::var(name).unwrap_or_default();
    let name: String = format!("{}-{}", var("USERNAME"), var("SESSIONNAME"))
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '_' })
        .collect();
    format!(r"\\.\pipe\mdview-{name}")
}

/// The claimed pipe: this process is the one that shows windows.
pub struct Listener(HANDLE);

// The handle is used by the listening thread alone.
unsafe impl Send for Listener {}

/// Tries to become the process that shows windows. `None` when another one already is.
pub fn claim() -> Option<Listener> {
    let handle = unsafe {
        CreateNamedPipeW(
            &HSTRING::from(pipe_name()),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            16,
            4096,
            0,
            None,
        )
    };
    (handle != INVALID_HANDLE_VALUE && !handle.is_invalid()).then_some(Listener(handle))
}

/// Requests accepted but not yet handled, and whether the listener has stopped accepting.
#[derive(Default)]
pub struct Gate {
    pending: u32,
    closing: bool,
}

/// Shared between the listening thread and the event loop, so that no request is accepted
/// while the process decides to exit.
#[derive(Clone, Default)]
pub struct Requests(Arc<Mutex<Gate>>);

impl Requests {
    /// The event loop has handled one request.
    pub fn handled(&self) {
        let mut gate = self.0.lock().unwrap();
        gate.pending = gate.pending.saturating_sub(1);
    }

    /// Stops accepting requests, unless one is on its way to the event loop.
    /// Returns whether the process may exit.
    pub fn close(&self) -> bool {
        let mut gate = self.0.lock().unwrap();
        gate.closing = gate.pending == 0;
        gate.closing
    }
}

impl Listener {
    fn handle(&self) -> HANDLE {
        self.0
    }

    /// Calls `on_request` (on another thread) for each request line from later launches.
    pub fn listen(self, on_request: impl Fn(String) + Send + 'static) -> Requests {
        let requests = Requests::default();
        let gate = requests.clone();
        std::thread::spawn(move || {
            let handle = self.handle();
            // The pipe lives as long as the process; the file must not close it.
            let mut pipe = ManuallyDrop::new(unsafe { File::from_raw_handle(handle.0) });
            loop {
                // An error here means a launcher connected before we waited: that is fine.
                let _ = unsafe { ConnectNamedPipe(handle, None) };
                let mut line = Vec::new();
                let mut byte = [0u8; 1];
                while matches!(pipe.read(&mut byte), Ok(1)) && byte[0] != b'\n' {
                    line.push(byte[0]);
                }
                if let Ok(line) = String::from_utf8(line) {
                    let mut gate = gate.0.lock().unwrap();
                    if !gate.closing && !line.is_empty() {
                        gate.pending += 1;
                        on_request(line);
                        let _ = pipe.write_all(b"+");
                        let _ = pipe.flush();
                    }
                }
                let _ = unsafe { DisconnectNamedPipe(handle) };
            }
        });
        requests
    }
}

/// Hands a request line to the process that shows windows. False when there is none, or
/// it did not take the request.
pub fn send(request: &str) -> bool {
    // That process is about to open a window on our behalf; let it come to the front.
    let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
    let name = pipe_name();
    for _ in 0..50 {
        match std::fs::OpenOptions::new().read(true).write(true).open(&name) {
            Ok(mut pipe) => {
                let mut answer = [0u8; 1];
                return pipe.write_all(format!("{request}\n").as_bytes()).is_ok()
                    && matches!(pipe.read(&mut answer), Ok(1));
            }
            // 231: the pipe is busy with another launcher. Anything else: nobody listens.
            Err(err) if err.raw_os_error() == Some(231) => {
                std::thread::sleep(Duration::from_millis(40));
            }
            Err(_) => return false,
        }
    }
    false
}
