use rustdesk_agent_mcp::automation::{validate_request, MAX_WIRE_BYTES};
use serde_json::{json, Value};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    os::windows::process::CommandExt,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::{mpsc, Mutex},
    thread,
    time::{Duration, Instant},
};

const LIMIT: usize = MAX_WIRE_BYTES + 1024;
const IDLE: Duration = Duration::from_secs(120);
static CHILD: Mutex<Option<Worker>> = Mutex::new(None);

fn read(reader: &mut impl BufRead) -> io::Result<Option<Value>> {
    let mut bytes = Vec::new();
    if reader
        .take(LIMIT as u64 + 1)
        .read_until(b'\n', &mut bytes)?
        == 0
    {
        return Ok(None);
    }
    if bytes.len() > LIMIT || bytes.last() != Some(&b'\n') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid UIA frame length",
        ));
    }
    Ok(Some(serde_json::from_slice(&bytes)?))
}

fn send(writer: &mut impl Write, data: &Value) -> io::Result<()> {
    let bytes = serde_json::to_vec(data)?;
    if bytes.len() >= LIMIT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "UIA frame too large",
        ));
    }
    writer.write_all(&bytes)?;
    writer.write_all(b"\n")?;
    writer.flush()
}

pub(super) fn serve() -> Result<(), String> {
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let provider = super::native::Provider::new()?;
    while let Some(request) = read(&mut input).map_err(|e| e.to_string())? {
        let result = validate_request(&request).and_then(|_| provider.call(&request));
        let mut response = match result {
            Ok(value) => json!({"id":request["id"],"result":value}),
            Err(e) => json!({"id":request["id"],"error":e}),
        };
        if response.to_string().len() >= LIMIT {
            response = json!({"id":request["id"],"error":"UIA response exceeds size limit"});
        }
        send(&mut output, &response).map_err(|e| e.to_string())?;
    }
    Ok(())
}

struct Worker {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    used: Instant,
}

impl Drop for Worker {
    fn drop(&mut self) {
        if let Err(e) = self.child.kill() {
            hbb_common::log::debug!("UIA worker already exited or kill failed: {e}");
        }
        if let Err(e) = self.child.wait() {
            hbb_common::log::warn!("Reaping UIA worker: {e}");
        }
    }
}

impl Worker {
    fn start() -> io::Result<Self> {
        let mut child = Command::new(std::env::current_exe()?)
            .arg("--mcp-uia-worker")
            .creation_flags(0x08000000)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let input = child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("Missing UIA stdin"))?;
        let output = BufReader::new(
            child
                .stdout
                .take()
                .ok_or_else(|| io::Error::other("Missing UIA stdout"))?,
        );
        let worker = Self {
            child,
            input,
            output,
            used: Instant::now(),
        };
        let pid = worker.child.id();
        thread::Builder::new()
            .name("uia-idle".into())
            .spawn(move || {
                let mut delay = IDLE;
                loop {
                    thread::sleep(delay);
                    let mut slot = CHILD.lock().unwrap();
                    let Some(worker) = slot.as_ref().filter(|w| w.child.id() == pid) else {
                        break;
                    };
                    delay = IDLE.saturating_sub(worker.used.elapsed());
                    if delay.is_zero() {
                        slot.take();
                        break;
                    }
                }
            })?;
        Ok(worker)
    }

    fn exchange(&mut self, request: &Value, active: impl Fn() -> bool) -> Result<Value, String> {
        let deadline = Instant::now() + Duration::from_secs(8);
        let Self {
            input,
            output,
            child,
            ..
        } = self;
        thread::scope(|scope| {
            let (tx, rx) = mpsc::channel();
            scope.spawn(move || {
                let result = send(input, request).and_then(|_| read(output));
                if tx.send(result).is_err() {
                    hbb_common::log::debug!("UIA request abandoned");
                }
            });
            loop {
                if !active() || Instant::now() >= deadline {
                    if let Err(e) = child.kill() {
                        hbb_common::log::warn!("Stopping UIA worker: {e}");
                    }
                    return Err("UIA timed out or cancelled; outcome may be unknown. Do not retry automatically".into());
                }
                match rx.recv_timeout(Duration::from_millis(10)) {
                    Ok(Ok(Some(reply))) if reply["id"] == request["id"] && active() => return Ok(reply),
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    _ => return Err("UIA worker disconnected or reply invalid; outcome unknown. Do not retry automatically".into()),
                }
            }
        })
    }
}

pub(super) fn request(request: &Value, active: impl Fn() -> bool) -> Result<Value, String> {
    validate_request(request)?;
    let mut slot = CHILD.lock().unwrap();
    if let Some(worker) = slot.as_mut() {
        if worker
            .child
            .try_wait()
            .map_err(|e| e.to_string())?
            .is_some()
        {
            slot.take();
        }
    }
    if slot.is_none() {
        *slot = Some(Worker::start().map_err(|e| format!("Start UIA worker: {e}"))?);
    }
    if !active() {
        return Err("UIA request cancelled before dispatch".into());
    }
    let worker = slot.as_mut().ok_or("Missing UIA worker")?;
    let mut reply = match worker.exchange(request, active) {
        Ok(reply) => reply,
        Err(error) => {
            slot.take();
            return Err(error);
        }
    };
    worker.used = Instant::now();
    if let Some(error) = reply["error"].as_str() {
        return Err(error.into());
    }
    Ok(reply["result"].take())
}
