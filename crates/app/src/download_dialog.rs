//! "Download": runs mc-downloader for the folder the dialog was opened on and shows its output.
//!
//! Four modes, the downloader's own subcommands: a URL (`fetch`), a modpack (`pack`), a Minecraft
//! version (`vanilla`), or a TOML script with several tasks (`run`).
//!
//! The download is a child process, not a linked library: mc-downloader's orchestration lives in
//! its binary, and the process boundary keeps Arke's build simple. Closing the dialog or Cancel
//! kills the child; its `.part` and `.part.state` stay, so starting it again resumes.

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, KeyBinding,
    Render, SharedString, Subscription, Window, actions, div, prelude::*,
};
use rust_i18n::t;

use crate::components::{Button, Checkbox, Dialog, DialogButtons, Segmented, segment};
use crate::net_dialog::{field, label};
use crate::text_input::{InputEvent, TextInput};
use crate::theme;

actions!(download_dialog, [DownloadCancel]);

const CONTEXT: &str = "DownloadDialog";
/// Lines kept; the dialog shows the last few.
const MAX_LINES: usize = 500;
/// Lines the dialog shows.
const LOG_SHOWN: usize = 12;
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
enum Mode {
    #[default]
    Fetch,
    Pack,
    Vanilla,
    Script,
}

impl Mode {
    const ALL: [Self; 4] = [Self::Fetch, Self::Pack, Self::Vanilla, Self::Script];

    const fn id(self) -> &'static str {
        match self {
            Self::Fetch => "download-mode-fetch",
            Self::Pack => "download-mode-pack",
            Self::Vanilla => "download-mode-vanilla",
            Self::Script => "download-mode-script",
        }
    }

    fn label(self) -> SharedString {
        match self {
            Self::Fetch => t!("download.url").into_owned().into(),
            Self::Pack => t!("download.mode_pack").into_owned().into(),
            Self::Vanilla => t!("download.mode_vanilla").into_owned().into(),
            Self::Script => t!("download.mode_script").into_owned().into(),
        }
    }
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

#[expect(
    clippy::struct_excessive_bools,
    reason = "independent switches of one dialog: appear, leaving, force, parallel"
)]
pub(crate) struct DownloadDialog {
    mode: Mode,
    /// Where the files go: the pane's folder when it opened, editable.
    folder: Entity<TextInput>,
    url: Entity<TextInput>,
    mirrors: Entity<TextInput>,
    pack_file: Entity<TextInput>,
    version: Entity<TextInput>,
    script: Entity<TextInput>,
    force: bool,
    parallel: bool,
    focus: FocusHandle,
    lines: Vec<SharedString>,
    status: Status,
    exit: Option<i32>,
    appear: bool,
    leaving: bool,
    /// Dropping it (Cancel, Close, the window) tells the waiter to kill the child.
    cancel: Option<flume::Sender<()>>,
    task: Option<gpui::Task<()>>,
    _inputs: Vec<Subscription>,
}

impl EventEmitter<DownloadEvent> for DownloadDialog {}

impl Focusable for DownloadDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl DownloadDialog {
    pub(crate) fn new(dest: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let folder = cx.new(|cx| TextInput::new("", cx).key_stop());
        folder.update(cx, |input, cx| {
            input.set_text(dest.to_string_lossy().as_ref(), cx);
        });
        let url = cx.new(|cx| TextInput::new("https://", cx).key_stop());
        let mirrors = cx.new(|cx| TextInput::new("", cx).key_stop());
        let pack_file = cx.new(|cx| TextInput::new("modpack.mrpack", cx).key_stop());
        let version = cx.new(|cx| TextInput::new("1.20.1", cx).key_stop());
        let script = cx.new(|cx| TextInput::new("tasks.toml", cx).key_stop());
        let inputs = [&folder, &url, &mirrors, &pack_file, &version, &script]
            .into_iter()
            .map(|input| cx.subscribe_in(input, window, Self::on_input))
            .collect();
        window.focus(&url.focus_handle(cx), cx);
        Self {
            mode: Mode::Fetch,
            folder,
            url,
            mirrors,
            pack_file,
            version,
            script,
            force: false,
            parallel: false,
            focus: cx.focus_handle(),
            lines: Vec::new(),
            status: Status::Idle,
            exit: None,
            appear: true,
            leaving: false,
            cancel: None,
            task: None,
            _inputs: inputs,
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
            // The Start button follows whether the fields are filled.
            InputEvent::Changed => cx.notify(),
        }
    }

    /// The command line for the mode, or `None` when a field it needs is empty.
    fn command_args(&self, cx: &Context<Self>) -> Option<Vec<String>> {
        let text = |input: &Entity<TextInput>| input.read(cx).text().trim().to_owned();
        let folder = text(&self.folder);
        let mut args = match self.mode {
            Mode::Fetch => {
                let url = text(&self.url);
                if url.is_empty() || folder.is_empty() {
                    return None;
                }
                let mut args = vec!["fetch".to_owned(), url, "--dir".to_owned(), folder];
                for mirror in text(&self.mirrors)
                    .split(',')
                    .map(str::trim)
                    .filter(|mirror| !mirror.is_empty())
                {
                    args.push("--mirror".to_owned());
                    args.push(mirror.to_owned());
                }
                if self.force {
                    args.push("--force".to_owned());
                }
                args
            }
            Mode::Pack => {
                let file = text(&self.pack_file);
                if file.is_empty() || folder.is_empty() {
                    return None;
                }
                vec!["pack".to_owned(), file, "--dir".to_owned(), folder]
            }
            Mode::Vanilla => {
                let version = text(&self.version);
                if version.is_empty() || folder.is_empty() {
                    return None;
                }
                vec!["vanilla".to_owned(), version, "--dir".to_owned(), folder]
            }
            Mode::Script => {
                let script = text(&self.script);
                if script.is_empty() {
                    return None;
                }
                let mut args = vec!["run".to_owned(), script];
                if self.parallel {
                    args.push("--parallel".to_owned());
                }
                args
            }
        };
        args.shrink_to_fit();
        Some(args)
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
        let Some(args) = self.command_args(cx) else {
            self.note(t!("download.missing").into_owned(), cx);
            return;
        };
        let Some(exe) = downloader_exe() else {
            self.note(t!("download.no_exe").into_owned(), cx);
            return;
        };
        let mut command = Command::new(&exe);
        command
            .args(&args)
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
                if !text.is_empty() && self.lines.last().is_none_or(|last| last.as_ref() != text) {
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

    fn render_modes(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut track = Segmented::new();
        for mode in Mode::ALL {
            let on = self.mode == mode;
            track = track.child(segment(
                div()
                    .id(mode.id())
                    .px(theme::s_8())
                    .py(theme::s_2())
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.mode = mode;
                        cx.notify();
                    }))
                    .child(mode.label()),
                on,
                theme::text_muted(),
            ));
        }
        track.into_div().into_any_element()
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one arm per mode, read as the form it draws"
    )]
    fn render_body(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity();
        match self.mode {
            Mode::Fetch => {
                let force = this;
                div()
                    .flex()
                    .flex_col()
                    .gap(theme::s_8())
                    .child(labelled(
                        t!("download.folder").into_owned(),
                        &self.folder,
                        window,
                        cx,
                    ))
                    .child(labelled(
                        t!("download.url").into_owned(),
                        &self.url,
                        window,
                        cx,
                    ))
                    .child(labelled(
                        t!("download.mirrors").into_owned(),
                        &self.mirrors,
                        window,
                        cx,
                    ))
                    .child(
                        Checkbox::new(
                            "download-force",
                            t!("download.force").into_owned(),
                            self.force,
                        )
                        .key_stop()
                        .text_size(theme::fs_13())
                        .on_toggle(move |want, _, cx| {
                            force.update(cx, |this, cx| {
                                this.force = want;
                                cx.notify();
                            });
                        }),
                    )
                    .into_any_element()
            }
            Mode::Pack => div()
                .flex()
                .flex_col()
                .gap(theme::s_8())
                .child(labelled(
                    t!("download.pack_file").into_owned(),
                    &self.pack_file,
                    window,
                    cx,
                ))
                .child(labelled(
                    t!("download.folder").into_owned(),
                    &self.folder,
                    window,
                    cx,
                ))
                .into_any_element(),
            Mode::Vanilla => div()
                .flex()
                .flex_col()
                .gap(theme::s_8())
                .child(labelled(
                    t!("download.version").into_owned(),
                    &self.version,
                    window,
                    cx,
                ))
                .child(labelled(
                    t!("download.folder").into_owned(),
                    &self.folder,
                    window,
                    cx,
                ))
                .into_any_element(),
            Mode::Script => {
                let parallel = this;
                div()
                    .flex()
                    .flex_col()
                    .gap(theme::s_8())
                    .child(labelled(
                        t!("download.script").into_owned(),
                        &self.script,
                        window,
                        cx,
                    ))
                    .child(
                        Checkbox::new(
                            "download-parallel",
                            t!("download.parallel").into_owned(),
                            self.parallel,
                        )
                        .key_stop()
                        .text_size(theme::fs_13())
                        .on_toggle(move |want, _, cx| {
                            parallel.update(cx, |this, cx| {
                                this.parallel = want;
                                cx.notify();
                            });
                        }),
                    )
                    .into_any_element()
            }
        }
    }
}

impl Render for DownloadDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let running = self.status == Status::Running;
        let ready = !running && self.command_args(cx).is_some();
        let status = self.status_text();
        let log: Vec<SharedString> = self.lines.iter().rev().take(LOG_SHOWN).rev().cloned().collect();
        let modes = self.render_modes(cx);
        let body = self.render_body(window, cx);
        Dialog::new("download-dialog", t!("download.title").into_owned())
            .appear(self.appear)
            .leaving(self.leaving.then(|| "download-dialog-leave".into()))
            .key_context(CONTEXT)
            .focus_scope(&self.focus)
            .on_action(cx.listener(|this, _: &DownloadCancel, _, cx| this.cancel_or_close(cx)))
            .on_dismiss(cx.listener(|this, _: &gpui::MouseDownEvent, _, cx| this.close(cx)))
            .child(modes)
            .child(body)
            .when(!log.is_empty(), |d| {
                d.child(theme::type_mono(
                    div()
                        .id("download-log")
                        .flex()
                        .flex_col()
                        .gap(theme::s_2())
                        .max_h(gpui::px(180.))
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
                Button::new("download-start", t!("download.title").into_owned())
                    .disabled(!ready)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.start(cx))),
            ))
    }
}

/// A label over its text box.
fn labelled(
    text: String,
    input: &Entity<TextInput>,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap(theme::s_4())
        .child(label(text))
        .child(field(input, window, cx))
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
