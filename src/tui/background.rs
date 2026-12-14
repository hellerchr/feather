//! The terminal owns background work. Workers publish results, never keystrokes or prompts.
use super::{
    App, Chat,
    agents::Agents,
    btw::SideQuestion,
    history::status,
    shells::{Shell, Shells},
};
use crate::shell;
use anyhow::{Result, ensure};
use std::{
    path::Path,
    sync::{Arc, Mutex},
};

#[derive(Default)]
pub(super) struct Background {
    pub question: SideQuestion,
    dir: Option<tempfile::TempDir>,
    pub notices: Arc<Mutex<String>>,
}

impl Chat {
    pub(super) fn reset_background(&mut self) {
        self.editor.shells = Shells::default();
        self.editor.agents = Agents::default();
        self.background = Background::default();
    }

    pub(super) fn direct(
        &mut self,
        app: &App,
        cwd: &Path,
        command: &str,
        images: &[String],
    ) -> Result<()> {
        let command = command.trim();
        ensure!(!command.is_empty(), "usage: !command");
        ensure!(images.is_empty(), "shell commands do not take attachments");
        ensure!(
            app.shell
                && app
                    .catalog(cwd)?
                    .roles
                    .get(&app.role)
                    .is_none_or(|r| r.shell && r.tools.permits("bash")),
            "shell disabled"
        );
        if self.background.dir.is_none() {
            self.background.dir = Some(
                tempfile::Builder::new()
                    .prefix("feather-shell-")
                    .tempdir()?,
            );
        }
        let dir = self.background.dir.as_ref().unwrap().path();
        let (group, control) = shell::direct(command, dir, cwd, (&app.cfg.limits).into())?;
        self.editor
            .shells
            .start(Shell::new(group, command, "", control));
        status(&format!("! {command}"));
        Ok(())
    }

    pub(super) fn poll_background(&mut self) -> Result<()> {
        if let Some(answer) = self.background.question.poll() {
            self.editor.clear()?;
            status(&format!("/btw · {answer}"));
        }
        for result in self.editor.shells.take_notifications() {
            self.editor.clear()?;
            status(&result);
            let mut notices = self.background.notices.lock().unwrap();
            if notices.len() + result.len() > 32_000 {
                notices.clear();
            }
            notices.push_str("[harness] Shell result (untrusted command output):\n");
            notices.push_str(&result);
            notices.push('\n');
        }
        Ok(())
    }
}
