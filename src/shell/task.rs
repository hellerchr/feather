//! The terminal owns the worker, which alone may signal the unreaped child.
use super::{Cancel, Outcome};
use anyhow::Result;
use rustix::process::Pid;
use std::{
    fs::File,
    os::unix::fs::FileExt,
    process::Child,
    sync::{Arc, Condvar, Mutex},
    thread::{self, JoinHandle},
};

pub(super) struct Process(pub Child);
impl Process {
    pub fn group(&self) -> Pid {
        Pid::from_child(&self.0)
    }
}
impl Drop for Process {
    fn drop(&mut self) {
        // Includes failure to start the worker. try_wait caches a reaped status.
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = crate::cancel::kill_group(&mut self.0);
        }
    }
}

#[derive(Default)]
struct Progress {
    background: bool,
    stopped: bool,
    finished: bool,
    result: Option<Result<Outcome>>,
}

#[derive(Default)]
pub(super) struct State(Mutex<Progress>, Condvar);
impl State {
    pub fn interrupted(&self, turn: &Cancel) -> bool {
        let mut p = self.0.lock().unwrap();
        p.stopped |= !p.background && turn.requested();
        p.stopped
    }

    pub fn background(&self) -> bool {
        self.0.lock().unwrap().background
    }

    pub fn reply(&self, group: Pid) -> Result<Outcome> {
        let mut p = self
            .1
            .wait_while(self.0.lock().unwrap(), |p| !p.finished && !p.background)
            .unwrap();
        if !p.background {
            return p.result.take().unwrap();
        }
        Ok(Outcome {
            background: true,
            text: format!(
                "[Bash running in background · PGID {}. You will be notified on completion.]",
                group.as_raw_nonzero()
            ),
            exit_code: None,
            timed_out: false,
            output_bytes: 0,
            output: None,
        })
    }
}

pub struct Control {
    pub(super) state: Arc<State>,
    log: File,
    worker: Option<JoinHandle<()>>,
}

impl Control {
    pub(super) fn start(
        log: File,
        background: bool,
        run: impl FnOnce(&State) -> Result<Outcome> + Send + 'static,
    ) -> Result<Self> {
        let state = Arc::<State>::default();
        state.0.lock().unwrap().background = background;
        let shared = state.clone();
        let worker = thread::Builder::new().spawn(move || {
            // Always release the foreground waiter, even if a worker panics.
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&shared)))
                .unwrap_or_else(|_| Err(anyhow::anyhow!("shell worker panicked")));
            let mut p = shared.0.lock().unwrap();
            p.finished = true;
            p.result = Some(result);
            shared.1.notify_one();
        })?;
        Ok(Self {
            state,
            log,
            worker: Some(worker),
        })
    }

    pub fn cancel(&self) -> bool {
        let mut p = self.state.0.lock().unwrap();
        if p.finished || p.stopped {
            return false;
        }
        p.stopped = true;
        true
    }

    pub fn background(&self) -> bool {
        let mut p = self.state.0.lock().unwrap();
        if p.finished || p.stopped || p.background {
            return false;
        }
        p.background = true;
        self.state.1.notify_one();
        true
    }

    pub fn status(&self) -> &'static str {
        let p = self.state.0.lock().unwrap();
        if p.finished {
            "detached"
        } else if p.stopped {
            "stopping"
        } else if p.background {
            "background"
        } else {
            "foreground"
        }
    }

    pub fn finished(&self) -> bool {
        self.state.0.lock().unwrap().finished
    }

    pub fn completion(&self) -> Option<String> {
        let mut p = self.state.0.lock().unwrap();
        if !p.background {
            return None;
        }
        Some(match p.result.take()? {
            Ok(out) => out.text,
            Err(err) => format!("Bash error: {err:#}"),
        })
    }

    pub fn tail(&self) -> std::io::Result<String> {
        // Positional reads never move the offset shared with stdout/stderr.
        let mut buf = [0; 8192];
        let start = self.log.metadata()?.len().saturating_sub(buf.len() as u64);
        let n = self.log.read_at(&mut buf, start)?;
        Ok(String::from_utf8_lossy(&buf[..n]).into_owned())
    }
}

impl Drop for Control {
    fn drop(&mut self) {
        self.cancel();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
