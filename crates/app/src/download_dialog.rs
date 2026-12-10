//! "Download URL to this folder": runs mc-downloader's `fetch` for the folder the dialog was
//! opened on and shows its output.
//!
//! The download is a child process, not a linked library: mc-downloader's orchestration lives in
//! its binary, and the process boundary keeps Arke's build simple. Closing the dialog or Cancel
//! kills the child; its `.part` and `.part.state` stay, so starting it again resumes.

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use gpui::{
    App, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, KeyBinding, Render,
    SharedString, Subscription, Window, actions, div, prelude::*, px,
};
use rust_i18n::t;

use crate::components::{Button, Dialog, DialogButtons};
use crate::net_dialog::{field, label};
use crate::text_input::{InputEvent, TextInput};
use crate::theme;

actions!(download_dialog, [DownloadCancel]);

const CONTEXT: &str = "DownloadDialog";
/// Lines kept; the dialog shows the last few.
const MAX_LINES: usize = 500;
/// Lines the dialog shows.
const LOG_SHOWN: usize = 14;
/// How often the waiter looks at the child.
const POLL: Duration = Duration::from_millis(50);
/// No console window for the console program we start.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("escape", DownloadCancel, Some(CONTEXT))]);
}

/// The dialog is done and the window can drop it (after the fade).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DownloadEvent {
    Closed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Status {
    #[default]
    Idle,
    Running,
    Done,
    Failed,
    Cancelled,
}

/// What the child process reports to the dialog.
enum Line {
    /// One line of its output (stdout or stderr).
    Out(String),
    /// It ended with this exit code (`None`: the code could not be read).
    Done(Option<i32>),
    /// It was killed on request.
    Cancelled,
}

pub(crate) struct DownloadDialog {
    /// The folder the URL downloads into: the pane's folder when it opened.
    dest: PathBuf,
    url: Entity<TextInput>,
    focus: FocusHandle,
    lines: Vec<SharedString>,
    status: Status,
    exit: Option<i32>,
    appear: bool,
    leaving: bool,
    /// Dropping it (Cancel, Close, the window) tells the waiter to kill the child.
    cancel: Option<flume::Sender<()>>,
    /// Kept alive: dropping the task would cancel the line reader.
    task: Option<gpui::Task<()>>,
    _input: Subscription,
}

impl EventEmitter<DownloadEvent> for DownloadDialog {}

impl Focusable for DownloadDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl DownloadDialog {
    pub(crate) fn new(dest: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let url = cx.new(|cx| TextInput::new(t!("download.url_hint").to_string(), cx).key_stop());
        let input = cx.subscribe_in(&url, window, Self::on_input);
        window.focus(&url.focus_handle(cx), cx);
        Self {
            dest,
            url,
            focus: cx.focus_handle(),
            lines: Vec::new(),
            status: Status::Idle,
            exit: None,
            appear: true,
            leaving: false,
            cancel: None,
            task: None,
            _input: input,
        }
    }

    /// Enter starts, Esc cancels while running or closes.
    fn on_input(
        &mut self,
        _: &Entity<TextInput>,
        event: &InputEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Confirm => self.start(cx),
            InputEvent::Cancel => self.cancel_or_close(cx),
            InputEvent::Changed => {}
        }
    }

    fn note(&mut self, line: String, cx: &mut Context<Self>) {
        if !line.is_empty() && self.lines.last().is_none_or(|last| last.as_ref() != line) {
            self.lines.push(line.into());
            if self.lines.len() > MAX_LINES {
                self.lines.drain(..self.lines.len() - MAX_LINES);
            }
        }
        cx.notify();
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        if self.status == Status::Running {
            return;
        }
        let url = self.url.read(cx).text().trim().to_owned();
        if url.is_empty() {
            self.note(t!("download.empty_url").into_owned(), cx);
            return;
        }
        let Some(exe) = downloader_exe() else {
            self.note(t!("download.no_exe").into_owned(), cx);
            return;
        };
        let mut command = Command::new(&exe);
        command
            .arg("fetch")
            .arg(&url)
            .arg("--dir")
            .arg(&self.dest)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(err) => {
                self.note(
                    t!("download.spawn_failed", error = err.to_string()).into_owned(),
                    cx,
                );
                return;
            }
        };

        let (tx, rx) = flume::unbounded::<Line>();
        let (cancel_tx, cancel_rx) = flume::bounded::<()>(1);
        if let Some(stdout) = child.stdout.take() {
            spawn_reader(stdout, tx.clone());
        }
        if let Some(stderr) = child.stderr.take() {
            spawn_reader(stderr, tx.clone());
        }
        spawn_waiter(child, tx, cancel_rx);

        self.cancel = Some(cancel_tx);
        self.status = Status::Running;
        self.exit = None;
        self.task = Some(cx.spawn(async move |this, cx| {
            while let Ok(line) = rx.recv_async().await {
                if this.update(cx, |this, cx| this.on_line(line, cx)).is_err() {
                    break;
                }
            }
        }));
        cx.notify();
    }

    fn on_line(&mut self, line: Line, cx: &mut Context<Self>) {
        match line {
            Line::Out(text) => {
                if !text.is_empty()
                    && self.lines.last().is_none_or(|last| last.as_ref() != text)
                {
                    self.lines.push(text.into());
                    if self.lines.len() > MAX_LINES {
                        self.lines.drain(..self.lines.len() - MAX_LINES);
                    }
                }
            }
            Line::Done(code) => {
                // A kill on request is reported as Cancelled, not as a failure.
                if self.status != Status::Cancelled {
                    self.status = if code == Some(0) {
                        Status::Done
                    } else {
                        Status::Failed
                    };
                }
                self.exit = code;
                self.cancel = None;
            }
            Line::Cancelled => {
                self.status = Status::Cancelled;
                self.cancel = None;
            }
        }
        cx.notify();
    }

    fn cancel_or_close(&mut self, cx: &mut Context<Self>) {
        if self.status == Status::Running {
            // Dropping the sender is what the waiter reads as "kill it".
            self.cancel = None;
            self.status = Status::Cancelled;
            cx.notify();
        } else {
            self.close(cx);
        }
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        if self.leaving {
            return;
        }
        self.cancel = None;
        self.leaving = true;
        cx.emit(DownloadEvent::Closed);
    }

    fn status_text(&self) -> SharedString {
        match self.status {
            Status::Idle => SharedString::default(),
            Status::Running => t!("download.running").into_owned().into(),
            Status::Done => t!("download.done").into_owned().into(),
            Status::Failed => {
                let code = self
                    .exit
                    .map_or_else(|| "?".to_owned(), |code| code.to_string());
                t!("download.failed", code = code).into_owned().into()
            }
            Status::Cancelled => t!("download.cancelled").into_owned().into(),
        }
    }
}

impl Render for DownloadDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let running = self.status == Status::Running;
        let status = self.status_text();
        let log: Vec<SharedString> = self.lines.iter().rev().take(LOG_SHOWN).rev().cloned().collect();
        Dialog::new("download-dialog", t!("download.title").into_owned())
            .appear(self.appear)
            .leaving(self.leaving.then(|| "download-dialog-leave".into()))
            .key_context(CONTEXT)
            .focus_scope(&self.focus)
            .on_action(
                cx.listener(|this, _: &DownloadCancel, _, cx| this.cancel_or_close(cx)),
            )
            .on_dismiss(cx.listener(|this, _: &gpui::MouseDownEvent, _, cx| this.close(cx)))
            .child(
                div()
                    .text_color(theme::text_muted())
                    .child(t!("download.dest", path = self.dest.display().to_string()).into_owned()),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(theme::s_4())
                    .child(label(t!("download.url").into_owned()))
                    .child(field(&self.url, window, cx)),
            )
            .when(!log.is_empty(), |d| {
                d.child(theme::type_mono(
                    div()
                        .id("download-log")
                        .flex()
                        .flex_col()
                        .gap(theme::s_2())
                        .max_h(px(180.))
                        .overflow_hidden()
                        .children(log),
                ))
            })
            .when(!status.is_empty(), |d| {
                d.child(div().text_color(theme::text_muted()).child(status))
            })
            .buttons(DialogButtons::new(
                Button::new(
                    "download-close",
                    if running {
                        t!("download.cancel").into_owned()
                    } else {
                        t!("download.close").into_owned()
                    },
                )
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.cancel_or_close(cx))),
                Button::new("download-start", t!("download.start").into_owned())
                    .disabled(running)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.start(cx))),
            ))
    }
}

/// The downloader this fork calls: `MC_DOWNLOADER_EXE`, else next to arke.exe, else on PATH.
fn downloader_exe() -> Option<PathBuf> {
    const NAME: &str = "mc-downloader.exe";
    if let Some(path) = std::env::var_os("MC_DOWNLOADER_EXE") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let candidate = dir.join(NAME);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(NAME))
        .find(|candidate| candidate.is_file())
}

/// Sends its output, line by line. Progress lines come back with `\r`, so each part of a line is
/// sent on its own.
fn spawn_reader(pipe: impl std::io::Read + Send + 'static, tx: flume::Sender<Line>) {
    crate::platform::spawn_thread("download-output", move || {
        use std::io::BufRead as _;
        let reader = std::io::BufReader::new(pipe);
        for line in reader.lines() {
            let Ok(line) = line else { break };
            for part in line.split('\r') {
                let part = part.trim();
                if part.is_empty() {
                    continue;
                }
                if tx.send(Line::Out(part.to_owned())).is_err() {
                    return;
                }
            }
        }
    });
}

/// Waits for the child, killing it when the dialog drops the cancel sender.
fn spawn_waiter(mut child: Child, tx: flume::Sender<Line>, cancel: flume::Receiver<()>) {
    crate::platform::spawn_thread("download-wait", move || {
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    let _ = tx.send(Line::Done(status.code()));
                    return;
                }
                Ok(None) => {}
                Err(_) => {
                    let _ = tx.send(Line::Done(None));
                    return;
                }
            }
            match cancel.try_recv() {
                Ok(()) | Err(flume::TryRecvError::Disconnected) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = tx.send(Line::Cancelled);
                    return;
                }
                Err(flume::TryRecvError::Empty) => {}
            }
            std::thread::sleep(POLL);
        }
    });
}
