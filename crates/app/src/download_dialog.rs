// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! "Download": runs mc-downloader for the folder the dialog was opened on and shows its output.
//!
//! Seven modes, the downloader's own subcommands: a URL (`fetch`), a modpack (`pack`), a
//! Minecraft version (`vanilla`), a TOML script with several tasks (`run`), mirror speeds
//! (`probe`), a local check of files (`verify`), or a config template (`init`). A run can be
//! queued while another one is downloading.
//!
//! The download is a child process, not a linked library: mc-downloader's orchestration lives in
//! its binary, and the process boundary keeps Arke's build simple. Closing the dialog or Cancel
//! kills the child; its `.part` and `.part.state` stay, so starting it again resumes.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, KeyBinding,
    Render, SharedString, Subscription, Window, actions, div, prelude::*,
};
use rust_i18n::t;

use crate::components::{Button, Checkbox, Dialog, DialogButtons, DialogWidth, Segmented, segment};
use crate::net_dialog::{field, label};
use crate::text_input::{InputEvent, TextInput};
use crate::theme;

actions!(download_dialog, [DownloadCancel]);

const CONTEXT: &str = "DownloadDialog";
/// Lines kept; the dialog shows the last few.
const MAX_LINES: usize = 500;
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
    Probe,
    Verify,
    Init,
}

impl Mode {
    const ALL: [Self; 7] = [
        Self::Fetch,
        Self::Pack,
        Self::Vanilla,
        Self::Script,
        Self::Probe,
        Self::Verify,
        Self::Init,
    ];

    const fn id(self) -> &'static str {
        match self {
            Self::Fetch => "download-mode-fetch",
            Self::Pack => "download-mode-pack",
            Self::Vanilla => "download-mode-vanilla",
            Self::Script => "download-mode-script",
            Self::Probe => "download-mode-probe",
            Self::Verify => "download-mode-verify",
            Self::Init => "download-mode-init",
        }
    }

    fn label(self) -> SharedString {
        match self {
            Self::Fetch => t!("download.url").into_owned().into(),
            Self::Pack => t!("download.mode_pack").into_owned().into(),
            Self::Vanilla => t!("download.mode_vanilla").into_owned().into(),
            Self::Script => t!("download.mode_script").into_owned().into(),
            Self::Probe => t!("download.mode_probe").into_owned().into(),
            Self::Verify => t!("download.mode_verify").into_owned().into(),
            Self::Init => t!("download.mode_init").into_owned().into(),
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
    /// One line of its output; `error` for stderr.
    Out { text: String, error: bool },
    /// It ended with this exit code (`None`: the code could not be read).
    Done(Option<i32>),
    /// It was killed on request.
    Cancelled,
}

/// A line in the dialog's log.
#[derive(Clone)]
struct LogLine {
    text: SharedString,
    /// From stderr: the downloader's complaints, drawn in the danger color.
    error: bool,
}

/// What a failed run most likely was, guessed from its last lines. Best effort until
/// mc-downloader reports structured errors (golden-courtyard/mc-downloader#25).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hint {
    Exists,
    Checksum,
    UnsafePath,
    Source,
    NotFound,
    Access,
    Disk,
    Network,
    /// The command line itself was wrong (exit code 2).
    Usage,
}

impl Hint {
    /// From the recent output, most specific first.
    fn detect(lines: &[LogLine]) -> Option<Self> {
        let text = lines
            .iter()
            .rev()
            .take(40)
            .map(|line| line.text.to_lowercase())
            .collect::<Vec<_>>()
            .join("\n");
        let has = |needles: &[&str]| needles.iter().any(|needle| text.contains(needle));
        if has(&["already exists"]) {
            Some(Self::Exists)
        } else if has(&["unsafe path"]) {
            Some(Self::UnsafePath)
        } else if has(&["checksum", "sha-1", "sha1", "sha256", "hash mismatch"]) {
            Some(Self::Checksum)
        } else if has(&["[source]", "no source", "source is not"]) {
            Some(Self::Source)
        } else if has(&["404"]) {
            Some(Self::NotFound)
        } else if has(&["access denied", "permission denied", "os error 5"]) {
            Some(Self::Access)
        } else if has(&["no space", "disk full", "os error 112"]) {
            Some(Self::Disk)
        } else if has(&[
            "dns",
            "timed out",
            "timeout",
            "connection",
            "connect",
            "tls",
        ]) {
            Some(Self::Network)
        } else {
            None
        }
    }

    fn text(self) -> SharedString {
        match self {
            Self::Exists => t!("download.hint_exists").into_owned().into(),
            Self::Checksum => t!("download.hint_checksum").into_owned().into(),
            Self::UnsafePath => t!("download.hint_unsafe").into_owned().into(),
            Self::Source => t!("download.hint_source").into_owned().into(),
            Self::NotFound => t!("download.hint_not_found").into_owned().into(),
            Self::Access => t!("download.hint_access").into_owned().into(),
            Self::Disk => t!("download.hint_disk").into_owned().into(),
            Self::Network => t!("download.hint_network").into_owned().into(),
            Self::Usage => t!("download.hint_usage").into_owned().into(),
        }
    }
}

/// One structured progress line: mc-downloader's `--json-progress`
/// (golden-courtyard/mc-downloader#25). Unknown fields and future versions are ignored.
#[derive(serde::Deserialize)]
struct ProgressLine {
    #[serde(default)]
    task: u32,
    /// Required: a log line that happens to be JSON is not progress.
    done: Option<u64>,
    #[serde(default)]
    total: u64,
    #[serde(default)]
    speed: u64,
    #[serde(default)]
    eta: Option<u64>,
    #[serde(default)]
    state: TaskState,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
enum TaskState {
    #[default]
    Running,
    Done,
    Failed,
}

/// What one task of a run shows.
#[derive(Clone, Copy, Debug, Default)]
struct TaskProgress {
    done: u64,
    /// 0: length unknown (the downloader streams to EOF).
    total: u64,
    speed: u64,
    eta: Option<u64>,
    state: TaskState,
}

/// The fields of mc-downloader's `.mc-run-summary.json` the dialog shows
/// (golden-courtyard/mc-downloader#22). Unknown fields are ignored.
#[derive(serde::Deserialize)]
struct Summary {
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    error_class: Option<String>,
    #[serde(default)]
    bytes: u64,
    #[serde(default)]
    retries: u64,
    #[serde(default)]
    sources: Vec<SourceSummary>,
    #[serde(default)]
    timings_ms: Timings,
}

#[derive(serde::Deserialize, Default)]
struct Timings {
    #[serde(default)]
    metadata: u64,
    #[serde(default)]
    transfer: u64,
}

#[derive(serde::Deserialize)]
struct SourceSummary {
    #[serde(default)]
    failures: u64,
}

impl Summary {
    /// The lines of the result card.
    fn lines(&self) -> Vec<SharedString> {
        let failures: u64 = self.sources.iter().map(|source| source.failures).sum();
        let seconds = (self.timings_ms.metadata + self.timings_ms.transfer) as f64 / 1000.0;
        let mut lines = Vec::new();
        lines.push(if self.ok {
            t!("download.done").into_owned().into()
        } else {
            let class = self.error_class.as_deref().unwrap_or("?");
            t!("download.summary_failed", class = class)
                .into_owned()
                .into()
        });
        lines.push(
            t!("download.summary_bytes", size = human_bytes(self.bytes))
                .into_owned()
                .into(),
        );
        lines.push(
            t!("download.summary_time", seconds = format!("{seconds:.1}"))
                .into_owned()
                .into(),
        );
        if self.retries > 0 {
            lines.push(
                t!("download.summary_retries", count = self.retries)
                    .into_owned()
                    .into(),
            );
        }
        if failures > 0 {
            lines.push(
                t!("download.summary_sources", count = failures)
                    .into_owned()
                    .into(),
            );
        }
        lines
    }
}

/// How the downloader binary was identified.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Build {
    /// Its SHA-256 matches the pinned one: what it supports is known.
    Known,
    /// A hash is pinned and this binary differs from it.
    Mismatch,
    /// There is no pinned hash to compare with.
    Unpinned,
}

/// The SHA-256 of the downloader build this fork was tested with, when no
/// `mc-downloader.sha256` sits next to the exe. Filled in when a build is adopted.
const EXPECTED_SHA256: Option<&str> = None;

#[expect(
    clippy::struct_excessive_bools,
    reason = "independent switches of one dialog: force, no-content-disposition, parallel, init force, require SHA-1, source share off, resume off, options page shown, one on/off per Options field, appear, leaving"
)]
pub(crate) struct DownloadDialog {
    mode: Mode,
    /// Where the files go: the pane's folder when it opened, editable.
    folder: Entity<TextInput>,
    url: Entity<TextInput>,
    name: Entity<TextInput>,
    sha1: Entity<TextInput>,
    sha256: Entity<TextInput>,
    size: Entity<TextInput>,
    mirrors: Entity<TextInput>,
    pack_file: Entity<TextInput>,
    version: Entity<TextInput>,
    script: Entity<TextInput>,
    probe_urls: Entity<TextInput>,
    probe_seconds: Entity<TextInput>,
    verify_paths: Entity<TextInput>,
    init_dir: Entity<TextInput>,
    proxy: Entity<TextInput>,
    retry: Entity<TextInput>,
    concurrency: Entity<TextInput>,
    piece_conns: Entity<TextInput>,
    timeout: Entity<TextInput>,
    max_speed: Entity<TextInput>,
    config: Entity<TextInput>,
    source_probe_threshold: Entity<TextInput>,
    source_cooldown_secs: Entity<TextInput>,
    force: bool,
    no_content_disposition: bool,
    parallel: bool,
    init_force: bool,
    require_sha1: bool,
    /// `--source-share off`: the old source selection, for comparison or a fallback.
    source_share_off: bool,
    /// Whether each Options field is passed: its text can stay while it is off.
    proxy_on: bool,
    retry_on: bool,
    concurrency_on: bool,
    piece_conns_on: bool,
    timeout_on: bool,
    max_speed_on: bool,
    config_on: bool,
    source_probe_threshold_on: bool,
    source_cooldown_on: bool,
    /// `--resume off`: the script starts over instead of resuming.
    resume_off: bool,
    /// The fields of the "Options" page are shown instead of the mode's.
    show_options: bool,
    /// Runs waiting for the current one, as their argument lists.
    queue: VecDeque<Vec<String>>,
    focus: FocusHandle,
    lines: Vec<LogLine>,
    /// Where the log is scrolled: it follows the newest line.
    log_scroll: gpui::ScrollHandle,
    /// What a failed run most likely was, shown under the status.
    hint: Option<Hint>,
    /// The tasks of a structured run, by the downloader's task id.
    tasks: BTreeMap<u32, TaskProgress>,
    /// The run summary read after the child ended, if it wrote one.
    summary: Option<Summary>,
    /// Where this run's summary goes (`--summary`), read and removed when it ends.
    summary_path: Option<PathBuf>,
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
    #[expect(
        clippy::too_many_lines,
        reason = "one text box per field the downloader takes, in its order"
    )]
    pub(crate) fn new(dest: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let folder = input("", cx);
        folder.update(cx, |input, cx| {
            input.set_text(dest.to_string_lossy().as_ref(), cx);
        });
        let url = input("https://", cx);
        let name = input("", cx);
        let sha1 = input("", cx);
        let sha256 = input("", cx);
        let size = input("", cx);
        let mirrors = input("", cx);
        let pack_file = input("modpack.mrpack", cx);
        let version = input("1.20.1", cx);
        let script = input("tasks.toml", cx);
        let probe_urls = input("", cx);
        let probe_seconds = input("5", cx);
        let verify_paths = input("", cx);
        let init_dir = input("", cx);
        let proxy = input("http://127.0.0.1:7897", cx);
        let retry = input("3", cx);
        let concurrency = input("16", cx);
        let piece_conns = input("4", cx);
        let timeout = input("30", cx);
        let max_speed = input("5M", cx);
        let config = input("", cx);
        let source_probe_threshold = input("1", cx);
        let source_cooldown_secs = input("2", cx);
        let inputs = [
            &folder,
            &url,
            &name,
            &sha1,
            &sha256,
            &size,
            &mirrors,
            &pack_file,
            &version,
            &script,
            &probe_urls,
            &probe_seconds,
            &verify_paths,
            &init_dir,
            &proxy,
            &retry,
            &concurrency,
            &piece_conns,
            &timeout,
            &max_speed,
            &config,
            &source_probe_threshold,
            &source_cooldown_secs,
        ]
        .into_iter()
        .map(|input| cx.subscribe_in(input, window, Self::on_input))
        .collect();
        window.focus(&url.focus_handle(cx), cx);
        Self {
            mode: Mode::Fetch,
            folder,
            url,
            name,
            sha1,
            sha256,
            size,
            mirrors,
            pack_file,
            version,
            script,
            probe_urls,
            probe_seconds,
            verify_paths,
            init_dir,
            proxy,
            retry,
            concurrency,
            piece_conns,
            timeout,
            max_speed,
            config,
            source_probe_threshold,
            source_cooldown_secs,
            force: false,
            no_content_disposition: false,
            parallel: false,
            init_force: false,
            require_sha1: false,
            source_share_off: false,
            proxy_on: false,
            retry_on: false,
            concurrency_on: false,
            piece_conns_on: false,
            timeout_on: false,
            max_speed_on: false,
            config_on: false,
            source_probe_threshold_on: false,
            source_cooldown_on: false,
            resume_off: false,
            show_options: false,
            queue: VecDeque::new(),
            focus: cx.focus_handle(),
            lines: Vec::new(),
            log_scroll: gpui::ScrollHandle::default(),
            hint: None,
            tasks: BTreeMap::new(),
            summary: None,
            summary_path: None,
            status: Status::Idle,
            exit: None,
            appear: true,
            leaving: false,
            cancel: None,
            task: None,
            _inputs: inputs,
        }
    }

    /// Enter starts (or queues), Esc cancels while running or closes.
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
    #[expect(clippy::too_many_lines, reason = "one arm per mode, as the CLI")]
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
                let name = text(&self.name);
                if !name.is_empty() {
                    args.extend(["--name".to_owned(), name]);
                }
                let sha1 = text(&self.sha1);
                if !sha1.is_empty() {
                    args.extend(["--sha1".to_owned(), sha1]);
                }
                let sha256 = text(&self.sha256);
                if !sha256.is_empty() {
                    args.extend(["--sha256".to_owned(), sha256]);
                }
                let size = text(&self.size);
                if !size.is_empty() {
                    args.extend(["--size".to_owned(), size]);
                }
                for mirror in text(&self.mirrors)
                    .split(',')
                    .map(str::trim)
                    .filter(|mirror| !mirror.is_empty())
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
                {
                    args.extend(["--mirror".to_owned(), mirror]);
                }
                if self.force {
                    args.push("--force".to_owned());
                }
                if self.no_content_disposition {
                    args.push("--no-content-disposition".to_owned());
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
                if self.resume_off {
                    args.extend(["--resume".to_owned(), "off".to_owned()]);
                }
                args
            }
            Mode::Probe => {
                let urls = split_list(&text(&self.probe_urls));
                if urls.is_empty() {
                    return None;
                }
                let mut args = vec!["probe".to_owned()];
                args.extend(urls);
                let seconds = text(&self.probe_seconds);
                if !seconds.is_empty() {
                    args.extend(["--seconds".to_owned(), seconds]);
                }
                args
            }
            Mode::Verify => {
                let paths = split_list(&text(&self.verify_paths));
                if paths.is_empty() {
                    return None;
                }
                let mut args = vec!["verify".to_owned()];
                args.extend(paths);
                let sha1 = text(&self.sha1);
                if !sha1.is_empty() {
                    args.extend(["--sha1".to_owned(), sha1]);
                }
                let sha256 = text(&self.sha256);
                if !sha256.is_empty() {
                    args.extend(["--sha256".to_owned(), sha256]);
                }
                args
            }
            Mode::Init => {
                let mut args = vec!["init".to_owned()];
                let dir = text(&self.init_dir);
                if !dir.is_empty() {
                    args.extend(["--dir".to_owned(), dir]);
                }
                if self.init_force {
                    args.push("--force".to_owned());
                }
                args
            }
        };
        args.extend(self.advanced_args(cx));
        Some(args)
    }

    /// The global flags of the Options page, every one only when set.
    fn advanced_args(&self, cx: &Context<Self>) -> Vec<String> {
        let text = |input: &Entity<TextInput>| input.read(cx).text().trim().to_owned();
        let mut args = Vec::new();
        for (on, flag, value) in [
            (self.proxy_on, "--proxy", text(&self.proxy)),
            (self.retry_on, "--retry", text(&self.retry)),
            (
                self.concurrency_on,
                "--concurrency",
                text(&self.concurrency),
            ),
            (
                self.piece_conns_on,
                "--piece-conns",
                text(&self.piece_conns),
            ),
            (self.timeout_on, "--timeout", text(&self.timeout)),
            (self.max_speed_on, "--max-speed", text(&self.max_speed)),
            (self.config_on, "--config", text(&self.config)),
            (
                self.source_probe_threshold_on,
                "--source-probe-threshold",
                text(&self.source_probe_threshold),
            ),
            (
                self.source_cooldown_on,
                "--source-cooldown-secs",
                text(&self.source_cooldown_secs),
            ),
        ] {
            if on && !value.is_empty() {
                args.push(flag.to_owned());
                args.push(value);
            }
        }
        if self.require_sha1 {
            args.push("--require-sha1".to_owned());
        }
        if self.source_share_off {
            args.extend(["--source-share".to_owned(), "off".to_owned()]);
        }
        args
    }

    fn note(&mut self, text: String, error: bool, cx: &mut Context<Self>) {
        if !text.is_empty()
            && self
                .lines
                .last()
                .is_none_or(|last| last.text.as_ref() != text)
        {
            self.lines.push(LogLine {
                text: text.into(),
                error,
            });
            if self.lines.len() > MAX_LINES {
                self.lines.drain(..self.lines.len() - MAX_LINES);
            }
        }
        cx.notify();
    }

    /// Starts the run, or queues it while one is downloading.
    fn start(&mut self, cx: &mut Context<Self>) {
        let Some(args) = self.command_args(cx) else {
            self.note(t!("download.missing").into_owned(), true, cx);
            return;
        };
        if self.status == Status::Running {
            self.queue.push_back(args);
            cx.notify();
            return;
        }
        self.run(args, cx);
    }

    fn run(&mut self, args: Vec<String>, cx: &mut Context<Self>) {
        let Some(exe) = downloader_exe() else {
            self.status = Status::Failed;
            self.note(t!("download.no_exe").into_owned(), true, cx);
            return;
        };
        self.status = Status::Running;
        self.exit = None;
        self.hint = None;
        self.tasks.clear();
        self.summary = None;
        self.summary_path = None;
        let mut args = args;
        // The script mode writes a run summary; a private file, so a stale one is never shown.
        if self.mode == Mode::Script {
            let path = summary_path();
            let _ = std::fs::remove_file(&path);
            args.push("--summary".to_owned());
            args.push(path.to_string_lossy().into_owned());
            self.summary_path = Some(path);
        }
        // Identify the build before running it: a pinned hash says what it can do, while a
        // version string only says what it claims (liumiaoqi/Arke#1).
        let (version, hash, build) = identify_downloader(&exe);
        let subcommand = args.first().cloned().unwrap_or_default();
        let use_json = match build {
            Build::Known => true,
            // Not the pinned bytes: ask the binary itself, and never refuse to run.
            Build::Mismatch | Build::Unpinned => supports_json_progress(&exe, &subcommand),
        };
        if use_json {
            args.push("--json-progress".to_owned());
        }
        // The log keeps every run: the queue's history is there.
        self.note(format!("> {}", args.join(" ")), false, cx);
        self.note(
            build_line(version.as_deref(), hash.as_deref(), build),
            build == Build::Mismatch,
            cx,
        );

        let mut command = Command::new(&exe);
        command
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // A relative path in a field (a script, a modpack) means the folder shown, not wherever
        // Arke was started from.
        let folder = self.folder.read(cx).text().trim().to_owned();
        if !folder.is_empty() {
            command.current_dir(&folder);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(err) => {
                self.status = Status::Failed;
                self.note(
                    t!("download.spawn_failed", error = err.to_string()).into_owned(),
                    true,
                    cx,
                );
                return;
            }
        };

        let (tx, rx) = flume::unbounded::<Line>();
        let (cancel_tx, cancel_rx) = flume::bounded::<()>(1);
        if let Some(stdout) = child.stdout.take() {
            spawn_reader(stdout, tx.clone(), false);
        }
        if let Some(stderr) = child.stderr.take() {
            spawn_reader(stderr, tx.clone(), true);
        }
        spawn_waiter(child, tx, cancel_rx);

        self.cancel = Some(cancel_tx);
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
            Line::Out { text, error } => {
                if !error
                    && text.starts_with('{')
                    && let Some((task, progress)) = parse_progress(&text)
                {
                    self.tasks.insert(task, progress);
                } else if !text.is_empty()
                    && self
                        .lines
                        .last()
                        .is_none_or(|last| last.text.as_ref() != text)
                {
                    self.lines.push(LogLine {
                        text: text.into(),
                        error,
                    });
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
                if code == Some(2) {
                    // clap: the arguments, not the download.
                    self.hint = Some(Hint::Usage);
                } else if code != Some(0) {
                    self.hint = Hint::detect(&self.lines);
                }
                if let Some(path) = self.summary_path.take() {
                    self.summary = read_summary(&path);
                    let _ = std::fs::remove_file(&path);
                }
                self.exit = code;
                self.cancel = None;
                // The next queued run starts after this update, not inside the task it would
                // replace.
                if let Some(next) = self.queue.pop_front() {
                    let this = cx.entity();
                    cx.defer(move |cx| {
                        this.update(cx, |this, cx| this.run(next, cx));
                    });
                }
            }
            Line::Cancelled => {
                self.status = Status::Cancelled;
                self.cancel = None;
            }
        }
        self.log_scroll.scroll_to_bottom();
        cx.notify();
    }

    fn cancel_or_close(&mut self, cx: &mut Context<Self>) {
        if self.status == Status::Running {
            // Dropping the sender is what the waiter reads as "kill it"; the queue goes too.
            self.cancel = None;
            self.queue.clear();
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
        self.queue.clear();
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
                    .px(theme::s_6())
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
        if self.show_options {
            return self.render_options(window, cx);
        }
        let this = cx.entity();
        match self.mode {
            Mode::Fetch => {
                let force = this.clone();
                let no_cd = this;
                div()
                    .flex()
                    .flex_col()
                    .gap(theme::s_8())
                    .child(pair(
                        labelled(t!("download.url").into_owned(), &self.url, window, cx),
                        labelled(t!("download.folder").into_owned(), &self.folder, window, cx),
                    ))
                    .child(pair(
                        labelled(t!("download.name").into_owned(), &self.name, window, cx),
                        labelled(
                            t!("download.mirrors").into_owned(),
                            &self.mirrors,
                            window,
                            cx,
                        ),
                    ))
                    .child(pair(
                        labelled(t!("download.sha1").into_owned(), &self.sha1, window, cx),
                        labelled(t!("download.sha256").into_owned(), &self.sha256, window, cx),
                    ))
                    .child(pair(
                        labelled(t!("download.size").into_owned(), &self.size, window, cx),
                        div(),
                    ))
                    .child(
                        div()
                            .flex()
                            .gap(theme::s_16())
                            .child(checkbox(
                                "download-force",
                                t!("download.force").into_owned(),
                                self.force,
                                move |want, cx| {
                                    force.update(cx, |this, cx| {
                                        this.force = want;
                                        cx.notify();
                                    });
                                },
                            ))
                            .child(checkbox(
                                "download-no-cd",
                                t!("download.no_cd").into_owned(),
                                self.no_content_disposition,
                                move |want, cx| {
                                    no_cd.update(cx, |this, cx| {
                                        this.no_content_disposition = want;
                                        cx.notify();
                                    });
                                },
                            )),
                    )
                    .into_any_element()
            }
            Mode::Pack => div()
                .flex()
                .flex_col()
                .gap(theme::s_8())
                .child(pair(
                    labelled(
                        t!("download.pack_file").into_owned(),
                        &self.pack_file,
                        window,
                        cx,
                    ),
                    labelled(t!("download.folder").into_owned(), &self.folder, window, cx),
                ))
                .into_any_element(),
            Mode::Vanilla => div()
                .flex()
                .flex_col()
                .gap(theme::s_8())
                .child(pair(
                    labelled(
                        t!("download.version").into_owned(),
                        &self.version,
                        window,
                        cx,
                    ),
                    labelled(t!("download.folder").into_owned(), &self.folder, window, cx),
                ))
                .into_any_element(),
            Mode::Script => {
                let parallel = this.clone();
                let resume = this;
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
                        div()
                            .flex()
                            .gap(theme::s_16())
                            .child(checkbox(
                                "download-parallel",
                                t!("download.parallel").into_owned(),
                                self.parallel,
                                move |want, cx| {
                                    parallel.update(cx, |this, cx| {
                                        this.parallel = want;
                                        cx.notify();
                                    });
                                },
                            ))
                            .child(checkbox(
                                "download-resume-off",
                                t!("download.resume_off").into_owned(),
                                self.resume_off,
                                move |want, cx| {
                                    resume.update(cx, |this, cx| {
                                        this.resume_off = want;
                                        cx.notify();
                                    });
                                },
                            )),
                    )
                    .into_any_element()
            }
            Mode::Probe => div()
                .flex()
                .flex_col()
                .gap(theme::s_8())
                .child(labelled(
                    t!("download.probe_urls").into_owned(),
                    &self.probe_urls,
                    window,
                    cx,
                ))
                .child(labelled(
                    t!("download.probe_seconds").into_owned(),
                    &self.probe_seconds,
                    window,
                    cx,
                ))
                .into_any_element(),
            Mode::Verify => div()
                .flex()
                .flex_col()
                .gap(theme::s_8())
                .child(labelled(
                    t!("download.verify_paths").into_owned(),
                    &self.verify_paths,
                    window,
                    cx,
                ))
                .child(pair(
                    labelled(t!("download.sha1").into_owned(), &self.sha1, window, cx),
                    labelled(t!("download.sha256").into_owned(), &self.sha256, window, cx),
                ))
                .into_any_element(),
            Mode::Init => {
                let overwrite = this;
                div()
                    .flex()
                    .flex_col()
                    .gap(theme::s_8())
                    .child(labelled(
                        t!("download.folder").into_owned(),
                        &self.init_dir,
                        window,
                        cx,
                    ))
                    .child(checkbox(
                        "download-init-force",
                        t!("download.init_force").into_owned(),
                        self.init_force,
                        move |want, cx| {
                            overwrite.update(cx, |this, cx| {
                                this.init_force = want;
                                cx.notify();
                            });
                        },
                    ))
                    .into_any_element()
            }
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one row per Options field, read as the form it draws"
    )]
    fn render_options(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity();
        let require = this.clone();
        let source = this;
        div()
            .flex()
            .flex_col()
            .gap(theme::s_8())
            .child(pair(
                option_field(
                    "download-proxy-on",
                    t!("download.proxy").into_owned(),
                    self.proxy_on,
                    &self.proxy,
                    window,
                    cx,
                    |this, on| this.proxy_on = on,
                ),
                option_field(
                    "download-config-on",
                    t!("download.config").into_owned(),
                    self.config_on,
                    &self.config,
                    window,
                    cx,
                    |this, on| this.config_on = on,
                ),
            ))
            .child(pair(
                option_field(
                    "download-retry-on",
                    t!("download.retry").into_owned(),
                    self.retry_on,
                    &self.retry,
                    window,
                    cx,
                    |this, on| this.retry_on = on,
                ),
                option_field(
                    "download-timeout-on",
                    t!("download.timeout").into_owned(),
                    self.timeout_on,
                    &self.timeout,
                    window,
                    cx,
                    |this, on| this.timeout_on = on,
                ),
            ))
            .child(pair(
                option_field(
                    "download-concurrency-on",
                    t!("download.concurrency").into_owned(),
                    self.concurrency_on,
                    &self.concurrency,
                    window,
                    cx,
                    |this, on| this.concurrency_on = on,
                ),
                option_field(
                    "download-piece-conns-on",
                    t!("download.piece_conns").into_owned(),
                    self.piece_conns_on,
                    &self.piece_conns,
                    window,
                    cx,
                    |this, on| this.piece_conns_on = on,
                ),
            ))
            .child(pair(
                option_field(
                    "download-max-speed-on",
                    t!("download.max_speed").into_owned(),
                    self.max_speed_on,
                    &self.max_speed,
                    window,
                    cx,
                    |this, on| this.max_speed_on = on,
                ),
                option_field(
                    "download-source-probe-threshold-on",
                    t!("download.source_probe_threshold").into_owned(),
                    self.source_probe_threshold_on,
                    &self.source_probe_threshold,
                    window,
                    cx,
                    |this, on| this.source_probe_threshold_on = on,
                ),
            ))
            .child(pair(
                option_field(
                    "download-source-cooldown-on",
                    t!("download.source_cooldown").into_owned(),
                    self.source_cooldown_on,
                    &self.source_cooldown_secs,
                    window,
                    cx,
                    |this, on| this.source_cooldown_on = on,
                ),
                div(),
            ))
            .child(
                div()
                    .flex()
                    .gap(theme::s_16())
                    .child(checkbox(
                        "download-require-sha1",
                        t!("download.require_sha1").into_owned(),
                        self.require_sha1,
                        move |want, cx| {
                            require.update(cx, |this, cx| {
                                this.require_sha1 = want;
                                cx.notify();
                            });
                        },
                    ))
                    .child(checkbox(
                        "download-source-share-off",
                        t!("download.source_share_off").into_owned(),
                        self.source_share_off,
                        move |want, cx| {
                            source.update(cx, |this, cx| {
                                this.source_share_off = want;
                                cx.notify();
                            });
                        },
                    )),
            )
            .into_any_element()
    }
}

impl Render for DownloadDialog {
    #[expect(
        clippy::too_many_lines,
        reason = "the dialog's element tree reads top to bottom"
    )]
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let running = self.status == Status::Running;
        let ready = self.command_args(cx).is_some();
        let status = self.status_text();
        let hint = self.hint.map_or_else(SharedString::default, Hint::text);
        let log: Vec<LogLine> = self.lines.clone();
        let tasks: Vec<(u32, TaskProgress)> = self
            .tasks
            .iter()
            .map(|(task, progress)| (*task, *progress))
            .collect();
        let show_task = tasks.len() > 1;
        let summary: Vec<SharedString> = self.summary.as_ref().map_or_default(Summary::lines);
        let queued = self.queue.len();
        let modes = self.render_modes(cx);
        let body = self.render_body(window, cx);
        Dialog::new("download-dialog", t!("download.title").into_owned())
            .width(DialogWidth::Form)
            .appear(self.appear)
            .leaving(self.leaving.then(|| "download-dialog-leave".into()))
            .key_context(CONTEXT)
            .focus_scope(&self.focus)
            .on_action(cx.listener(|this, _: &DownloadCancel, _, cx| this.cancel_or_close(cx)))
            .on_dismiss(cx.listener(|this, _: &gpui::MouseDownEvent, _, cx| this.close(cx)))
            .child(modes)
            .child(body)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        Button::new("download-options", t!("download.options").into_owned())
                            .variant(crate::components::ButtonVariant::Subtle)
                            .key_stop()
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.show_options = !this.show_options;
                                // The keyboard goes where the form now is, so a screen reader
                                // reads the change instead of silence.
                                let handle = if this.show_options {
                                    this.proxy.focus_handle(cx)
                                } else {
                                    this.url.focus_handle(cx)
                                };
                                window.focus(&handle, cx);
                                cx.notify();
                            })),
                    )
                    .when(queued > 0, |d| {
                        d.child(
                            div()
                                .text_color(theme::text_muted())
                                .child(t!("download.queued", count = queued).into_owned()),
                        )
                    }),
            )
            .when(!tasks.is_empty(), |d| {
                d.child(
                    div().flex().flex_col().gap(theme::s_4()).children(
                        tasks
                            .into_iter()
                            .map(|(task, progress)| progress_row(task, progress, show_task)),
                    ),
                )
            })
            .when(!summary.is_empty(), |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(theme::s_2())
                        .rounded(theme::r_8())
                        .bg(theme::wash())
                        .p(theme::s_8())
                        .children(summary.into_iter().map(|line| div().child(line))),
                )
            })
            .when(!log.is_empty(), |d| {
                d.child(theme::type_mono(
                    div()
                        .id("download-log")
                        .flex()
                        .flex_col()
                        .gap(theme::s_2())
                        .max_h(gpui::px(150.))
                        .overflow_y_scroll()
                        .track_scroll(&self.log_scroll)
                        .children(log.into_iter().map(|line| {
                            div()
                                .text_color(if line.error {
                                    theme::danger()
                                } else {
                                    theme::text()
                                })
                                .child(line.text)
                        })),
                ))
            })
            .when(!status.is_empty(), |d| {
                d.child(div().text_color(theme::text_muted()).child(status))
            })
            .when(!hint.is_empty(), |d| {
                d.child(div().text_color(theme::danger()).child(hint))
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
                Button::new(
                    "download-start",
                    if running {
                        t!("download.queue").into_owned()
                    } else {
                        t!("download.title").into_owned()
                    },
                )
                .disabled(!ready)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.start(cx))),
            ))
    }
}

/// A text box of the dialog, a Tab stop.
fn input(placeholder: &str, cx: &mut Context<DownloadDialog>) -> Entity<TextInput> {
    cx.new(|cx| TextInput::new(placeholder, cx).key_stop())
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

/// A field with a switch: its text stays while off, and only an on, filled field is passed.
fn option_field(
    id: &'static str,
    text: String,
    on: bool,
    input: &Entity<TextInput>,
    window: &Window,
    cx: &mut Context<DownloadDialog>,
    set: fn(&mut DownloadDialog, bool),
) -> impl IntoElement + use<> {
    let this = cx.entity();
    div()
        .flex()
        .flex_col()
        .gap(theme::s_4())
        .child(checkbox(id, text, on, move |want, cx| {
            this.update(cx, |this, cx| {
                set(this, want);
                cx.notify();
            });
        }))
        .child(field(input, window, cx))
}

/// Two fields side by side, each half the row.
fn pair(left: impl IntoElement, right: impl IntoElement) -> impl IntoElement {
    div()
        .flex()
        .gap(theme::s_8())
        .child(div().flex_1().child(left))
        .child(div().flex_1().child(right))
}

fn checkbox(
    id: &'static str,
    text: String,
    on: bool,
    toggle: impl Fn(bool, &mut App) + 'static,
) -> AnyElement {
    Checkbox::new(id, text, on)
        .key_stop()
        .text_size(theme::fs_13())
        .on_toggle(move |want, _, cx| toggle(want, cx))
        .into_any_element()
}

/// A comma-separated field as its items.
fn split_list(text: &str) -> Vec<String> {
    text.split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_owned)
        .collect()
}

/// One task's bar and numbers. `show_task` names it when a run has several.
fn progress_row(task: u32, progress: TaskProgress, show_task: bool) -> impl IntoElement {
    let fraction = if progress.total == 0 {
        // Unknown length: nothing to fill, but a finished task is not still running.
        if progress.state == TaskState::Running {
            0.0
        } else {
            1.0
        }
    } else {
        (progress.done as f32 / progress.total as f32).clamp(0.0, 1.0)
    };
    let numbers = if progress.total == 0 {
        format!(
            "{}  {}",
            human_bytes(progress.done),
            human_rate(progress.speed)
        )
    } else {
        format!(
            "{} / {}  {}  ETA {}",
            human_bytes(progress.done),
            human_bytes(progress.total),
            human_rate(progress.speed),
            mmss(progress.eta.unwrap_or(0))
        )
    };
    let track = div()
        .h(gpui::px(6.))
        .w_full()
        .flex()
        .rounded(theme::r_4())
        .bg(theme::wash())
        .overflow_hidden();
    let track = if progress.total == 0 && progress.state == TaskState::Running {
        // Unknown length: a segment traveling the track instead of a fraction.
        track.child(gpui::AnimationExt::with_animation(
            div()
                .h_full()
                .w(gpui::relative(0.3))
                .rounded(theme::r_4())
                .bg(theme::signal()),
            "download-indeterminate",
            gpui::Animation::new(Duration::from_millis(900)).repeat(),
            |el, delta| el.ml(gpui::relative(delta * 0.7)),
        ))
    } else {
        let color = if progress.state == TaskState::Failed {
            theme::danger()
        } else {
            theme::signal()
        };
        track.child(div().h_full().w(gpui::relative(fraction)).bg(color))
    };
    div()
        .flex()
        .flex_col()
        .gap(theme::s_2())
        .child(
            div()
                .flex()
                .justify_between()
                .when(show_task, |d| d.child(format!("#{}", task + 1)))
                .child(numbers),
        )
        .child(track)
}

/// A structured progress line, if this line is one.
fn parse_progress(text: &str) -> Option<(u32, TaskProgress)> {
    let line: ProgressLine = serde_json::from_str(text).ok()?;
    Some((
        line.task,
        TaskProgress {
            done: line.done?,
            total: line.total,
            speed: line.speed,
            eta: line.eta,
            state: line.state,
        },
    ))
}

/// Whether this build of the downloader takes `--json-progress` (its issue #25): its help lists
/// it. A help that fails to run answers no, leaving the plain log.
fn supports_json_progress(exe: &Path, subcommand: &str) -> bool {
    let mut command = Command::new(exe);
    command
        .arg(subcommand)
        .arg("--help")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
        .output()
        .is_ok_and(|out| String::from_utf8_lossy(&out.stdout).contains("--json-progress"))
}

/// A private file for one run's summary, in the temp folder.
fn summary_path() -> PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    std::env::temp_dir().join(format!(
        "arke-mc-summary-{}-{stamp}.json",
        std::process::id()
    ))
}

/// The summary a run wrote, if it is there and readable.
fn read_summary(path: &Path) -> Option<Summary> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

/// Bytes as the downloader prints them (1024-based).
fn human_bytes(bytes: u64) -> String {
    const K: f64 = 1024.0;
    let value = bytes as f64;
    if value < K {
        format!("{bytes} B")
    } else if value < K * K {
        format!("{:.1} KB", value / K)
    } else if value < K * K * K {
        format!("{:.1} MB", value / (K * K))
    } else {
        format!("{:.2} GB", value / (K * K * K))
    }
}

fn human_rate(bytes: u64) -> String {
    format!("{}/s", human_bytes(bytes))
}

fn mmss(seconds: u64) -> String {
    format!("{:02}:{:02}", seconds / 60, seconds % 60)
}

/// The version it reports, its SHA-256, and whether it is the pinned build.
fn identify_downloader(exe: &Path) -> (Option<String>, Option<String>, Build) {
    let mut command = Command::new(exe);
    command
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let version = command
        .output()
        .ok()
        .and_then(|out| {
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .next()
                .map(|line| line.trim().to_owned())
        })
        .filter(|line| !line.is_empty());
    let hash = sha256_file(exe);
    let build = match (expected_sha256(exe), hash.as_deref()) {
        (None, _) | (_, None) => Build::Unpinned,
        (Some(expected), Some(hash)) if expected.eq_ignore_ascii_case(hash) => Build::Known,
        (Some(_), Some(_)) => Build::Mismatch,
    };
    (version, hash, build)
}

/// The pinned hash: a `mc-downloader.sha256` next to the exe wins over the constant, so a local
/// build is adopted by writing one file rather than rebuilding Arke.
fn expected_sha256(exe: &Path) -> Option<String> {
    let file = exe.with_file_name("mc-downloader.sha256");
    std::fs::read_to_string(file)
        .ok()
        .and_then(|text| text.split_whitespace().next().map(str::to_owned))
        .filter(|hash| !hash.is_empty())
        .or_else(|| EXPECTED_SHA256.map(str::to_owned))
}

fn sha256_file(path: &Path) -> Option<String> {
    use sha2::Digest as _;
    use std::fmt::Write as _;
    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = sha2::Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = std::io::Read::read(&mut file, &mut buffer).ok()?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        write!(hex, "{byte:02x}").ok()?;
    }
    Some(hex)
}

/// The log's first line of a run: what runs, which bytes, and whether they were identified.
fn build_line(version: Option<&str>, hash: Option<&str>, build: Build) -> String {
    let version = version.unwrap_or("mc-downloader");
    let hash = hash.map_or_else(
        || "sha256:?".to_owned(),
        |hash| format!("sha256:{}", &hash[..hash.len().min(8)]),
    );
    let state = match build {
        Build::Known => t!("download.build_known").into_owned(),
        Build::Mismatch => t!("download.build_mismatch").into_owned(),
        Build::Unpinned => t!("download.build_unpinned").into_owned(),
    };
    format!("{version}  {hash}  ({state})")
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
/// sent on its own. Read lossily: a file name or a system message in another code page must not
/// end the log.
fn spawn_reader(pipe: impl std::io::Read + Send + 'static, tx: flume::Sender<Line>, error: bool) {
    crate::platform::spawn_thread("download-output", move || {
        use std::io::BufRead as _;
        let mut reader = std::io::BufReader::new(pipe);
        let mut buffer = Vec::new();
        loop {
            buffer.clear();
            match reader.read_until(b'\n', &mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            let text = String::from_utf8_lossy(&buffer);
            for part in text.split('\r') {
                let part = part.trim();
                if part.is_empty() {
                    continue;
                }
                if tx
                    .send(Line::Out {
                        text: part.to_owned(),
                        error,
                    })
                    .is_err()
                {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_lines_parse_and_other_json_does_not() {
        let (task, progress) = parse_progress(
            r#"{"v":1,"task":2,"done":1048576,"total":0,"speed":524288,"eta":null,"state":"running","future":true}"#,
        )
        .expect("a progress line");
        assert_eq!(task, 2);
        assert_eq!(progress.done, 1048576);
        assert_eq!(progress.total, 0, "unknown length");
        assert_eq!(progress.state, TaskState::Running);

        assert!(parse_progress("plain log line").is_none());
        assert!(parse_progress("{ not json").is_none());
        assert!(
            parse_progress(r#"{"hello":"world"}"#).is_none(),
            "JSON without done is a log line"
        );
    }

    #[test]
    fn failed_state_is_kept() {
        let (_, progress) = parse_progress(
            r#"{"v":1,"task":0,"done":5,"total":5,"speed":0,"eta":0,"state":"failed"}"#,
        )
        .expect("a progress line");
        assert_eq!(progress.state, TaskState::Failed);
    }

    #[test]
    fn numbers_read_like_the_downloader() {
        assert_eq!(human_bytes(999), "999 B");
        assert_eq!(human_bytes(2048), "2.0 KB");
        assert_eq!(human_bytes(3 * 1024 * 1024), "3.0 MB");
        assert_eq!(mmss(125), "02:05");
    }

    #[test]
    fn a_pinned_hash_file_is_read() {
        let dir = tempfile::tempdir().expect("tempdir");
        let exe = dir.path().join("mc-downloader.exe");
        std::fs::write(&exe, b"x").expect("write");
        std::fs::write(
            dir.path().join("mc-downloader.sha256"),
            "ABCDEF  mc-downloader.exe\n",
        )
        .expect("write");
        assert_eq!(expected_sha256(&exe).as_deref(), Some("ABCDEF"));
    }

    #[test]
    fn sha256_matches_a_known_vector() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("abc.bin");
        std::fs::write(&file, b"abc").expect("write");
        assert_eq!(
            sha256_file(&file).as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
    }

    #[test]
    fn the_run_summary_parses_what_the_downloader_writes() {
        let summary: Summary = serde_json::from_str(
            r#"{"version":"0.7.0-rc.2","ok":false,"error_class":"hash_mismatch","bytes":1073741824,"pieces":1024,"sources":[{"id":"assets","pieces":1024,"failures":3,"ewma_bps":5242880}],"retries":12,"resume":{"attempted":true,"skipped_pieces":0},"timings_ms":{"metadata":812,"transfer":21400}}"#,
        )
        .expect("the summary");
        let lines = summary.lines();
        assert!(lines[0].contains("hash_mismatch"));
        assert!(lines[1].contains("1.00 GB"));
        assert!(lines[2].contains("22.2"));
        assert!(lines[3].contains("12"));
        assert!(lines[4].contains('3'));
    }

    #[test]
    fn lists_split_on_commas_and_drop_blanks() {
        assert_eq!(
            split_list("a, b ,, c "),
            vec!["a".to_owned(), "b".to_owned(), "c".to_owned()]
        );
        assert!(split_list("  ").is_empty());
    }
}
