//! Only interactive turns need an interruptible wait. The normal CLI runs inline.
use anyhow::{Result, bail, ensure};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

/// Only for unreaped children started in their own process group.
pub fn kill_group(child: &mut std::process::Child) -> std::io::Result<()> {
    use rustix::process::{Pid, Signal, kill_process_group};
    if kill_process_group(Pid::from_child(child), Signal::KILL).is_err() {
        let _ = child.kill();
    }
    child.wait().map(|_| ())
}

#[derive(Clone, Default)]
pub struct Cancel(Option<Arc<Signal>>);

#[derive(Default)]
struct Signal {
    requested: AtomicBool,
    parent: Cancel,
}

impl Cancel {
    pub fn enabled() -> Self {
        Self(Some(Arc::default()))
    }

    /// Stopping a task stops its descendants, never its parent or siblings.
    pub fn child(&self) -> Self {
        Self(self.0.as_ref().map(|_| {
            Arc::new(Signal {
                parent: self.clone(),
                ..Signal::default()
            })
        }))
    }

    pub fn request(&self) {
        if let Some(flag) = &self.0 {
            flag.requested.store(true, Ordering::Release);
        }
    }

    pub fn requested(&self) -> bool {
        self.0
            .as_ref()
            .is_some_and(|flag| flag.requested.load(Ordering::Acquire) || flag.parent.requested())
    }

    pub fn check(&self) -> Result<()> {
        ensure!(!self.requested(), "turn cancelled");
        Ok(())
    }

    pub fn wait<T>(&self, rx: &mpsc::Receiver<T>, deadline: Option<Instant>) -> Result<T> {
        loop {
            self.check()?;
            ensure!(
                deadline.is_none_or(|d| Instant::now() < d),
                "permission request timed out"
            );
            match rx.recv_timeout(Duration::from_millis(25)) {
                Ok(value) => return Ok(value),
                Err(mpsc::RecvTimeoutError::Disconnected) => bail!("worker disconnected"),
                Err(mpsc::RecvTimeoutError::Timeout) => (),
            }
        }
    }

    // A cancelled blocking HTTP request may finish up to its configured timeout.
    // The worker never owns the session or executes tools. Drop late replies.
    pub fn http<T: Send + 'static>(
        &self,
        send: impl FnOnce(&mut dyn FnMut(&str) -> Result<()>) -> T + Send + 'static,
        emit: &mut dyn FnMut(&str) -> Result<()>,
    ) -> Result<T> {
        if self.0.is_none() {
            return Ok(send(emit));
        }
        enum Part<T> {
            Text(String),
            Done(T),
        }
        self.check()?;
        // Bounded backpressure. Only the prompt thread talks to the editor,
        // so dropping this receiver on cancellation also stops late deltas.
        let (tx, rx) = mpsc::sync_channel(8);
        thread::Builder::new().spawn(move || {
            let result = send(&mut |text| {
                tx.send(Part::Text(text.to_owned()))
                    .map_err(|_| anyhow::anyhow!("stream closed"))
            });
            let _ = tx.send(Part::Done(result));
        })?;
        loop {
            match self.wait(&rx, None)? {
                Part::Text(text) => emit(&text)?,
                Part::Done(result) => return Ok(result),
            }
        }
    }

    pub fn sleep(&self, mut remaining: Duration) -> Result<()> {
        if self.0.is_none() {
            thread::sleep(remaining);
            return Ok(());
        }
        while !remaining.is_zero() {
            self.check()?;
            let step = remaining.min(Duration::from_millis(25));
            thread::sleep(step);
            remaining -= step;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::Cancel;

    #[test]
    fn cancellation_only_flows_down_the_agent_tree() {
        let root = Cancel::enabled();
        let first = root.child();
        let nested = first.child();
        let second = root.child();
        first.request();
        assert!(first.requested());
        assert!(nested.requested());
        assert!(!root.requested());
        assert!(!second.requested());
        root.request();
        assert!(second.requested());
        assert!(second.child().requested());
    }
}
