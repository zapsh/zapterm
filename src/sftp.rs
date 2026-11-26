use gpui_kit as gpui;

use std::sync::Arc;
use std::time::Duration;

use crossbeam_channel::{unbounded, Receiver, RecvTimeoutError, Sender, TryRecvError};
use gpui::prelude::*;
use gpui::{
    div, px, App, AsyncApp, Context, Entity, FocusHandle, Focusable, SharedString, WeakEntity,
    Window,
};
use gpui_kit::component::*;
use gpui_kit::component::button::*;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::theme::ActiveTheme;
use russh::client::{Config as SshConfig, Handle, Handler};
use russh::keys::PublicKeyOrCertificate;
use russh_sftp::{client::SftpSession, protocol::OpenFlags};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Clone, Debug)]
pub struct SftpConfig {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
}

#[derive(Clone, Debug)]
pub struct FileEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
}

#[derive(Debug)]
pub enum Command {
    Connect(SftpConfig),
    List(String),
    Mkdir(String),
    Remove(String),
    Upload { local: String, remote: String },
    Download { remote: String, local: String },
    Disconnect,
}

#[derive(Debug)]
pub enum SftpEvent {
    Status(String),
    Connected(String),
    Listed { path: String, entries: Vec<FileEntry> },
    Error(String),
}

struct ClientHandler;

impl Handler for ClientHandler {
    type Error = anyhow::Error;

    async fn check_server_key(
        &mut self,
        _key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        Ok(true)
    }
}

struct Connection {
    ssh: Handle<ClientHandler>,
    sftp: SftpSession,
}

struct WorkerState {
    connection: Option<Connection>,
    cwd: String,
}

impl Default for WorkerState {
    fn default() -> Self {
        Self {
            connection: None,
            cwd: "/".to_string(),
        }
    }
}

fn join_remote(base: &str, name: &str) -> String {
    if name.starts_with('/') {
        name.to_string()
    } else if base == "/" {
        format!("/{}", name)
    } else {
        format!("{}/{}", base.trim_end_matches('/'), name)
    }
}

async fn handle_command(
    state: &mut WorkerState,
    cmd: Command,
    tx: &Sender<SftpEvent>,
) {
    match cmd {
        Command::Connect(config) => {
            let _ = tx.send(SftpEvent::Status(format!(
                "Connecting to {}@{}:{}...",
                config.username, config.host, config.port
            )));
            let connect_result = async {
                let mut ssh = russh::client::connect(
                    Arc::new(SshConfig::default()),
                    (config.host.as_str(), config.port),
                    ClientHandler,
                )
                .await?;
                let auth = ssh
                    .authenticate_password(&config.username, &config.password)
                    .await?;
                if !auth.success() {
                    anyhow::bail!("authentication failed");
                }
                let channel = ssh.channel_open_session().await?;
                channel.request_subsystem(true, "sftp").await?;
                let sftp = SftpSession::new(channel.into_stream()).await?;
                let cwd = sftp
                    .canonicalize(".")
                    .await
                    .map(|p| String::from_utf8_lossy(p.as_bytes()).to_string())
                    .unwrap_or_else(|_| "/".to_string());
                Ok::<_, anyhow::Error>((ssh, sftp, cwd))
            }
            .await;

            match connect_result {
                Ok((ssh, sftp, cwd)) => {
                    state.connection = Some(Connection { ssh, sftp });
                    state.cwd = cwd.clone();
                    let _ = tx.send(SftpEvent::Connected(cwd.clone()));
                    list_dir(state, &cwd, tx).await;
                }
                Err(err) => {
                    let _ = tx.send(SftpEvent::Error(format!("Connection failed: {:#}", err)));
                }
            }
        }
        Command::List(path) => list_dir(state, &path, tx).await,
        Command::Mkdir(path) => {
            match &state.connection {
                Some(conn) => match conn.sftp.create_dir(&path).await {
                    Ok(()) => {
                        let _ = tx.send(SftpEvent::Status(format!("Created {}", path)));
                        let cwd = state.cwd.clone();
                        list_dir(state, &cwd, tx).await;
                    }
                    Err(err) => {
                        let _ = tx.send(SftpEvent::Error(format!("mkdir failed: {}", err)));
                    }
                },
                None => send_not_connected(tx),
            }
        }
        Command::Remove(path) => {
            match &state.connection {
                Some(conn) => {
                    let result = match conn.sftp.metadata(&path).await {
                        Ok(meta) if meta.file_type().is_dir() => conn.sftp.remove_dir(&path).await,
                        Ok(_) => conn.sftp.remove_file(&path).await,
                        Err(_) => conn.sftp.remove_file(&path).await,
                    };
                    match result {
                        Ok(()) => {
                            let _ = tx.send(SftpEvent::Status(format!("Removed {}", path)));
                            let cwd = state.cwd.clone();
                            list_dir(state, &cwd, tx).await;
                        }
                        Err(err) => {
                            let _ = tx.send(SftpEvent::Error(format!("remove failed: {}", err)));
                        }
                    }
                }
                None => send_not_connected(tx),
            }
        }
        Command::Upload { local, remote } => {
            match &state.connection {
                Some(conn) => {
                    let result = async {
                        let bytes = tokio::fs::read(&local).await?;
                        let mut file = conn
                            .sftp
                            .open_with_flags(
                                &remote,
                                OpenFlags::CREATE | OpenFlags::TRUNCATE | OpenFlags::WRITE,
                            )
                            .await?;
                        file.write_all(&bytes).await?;
                        file.shutdown().await?;
                        Ok::<_, anyhow::Error>(bytes.len())
                    }
                    .await;
                    match result {
                        Ok(n) => {
                            let _ = tx.send(SftpEvent::Status(format!(
                                "Uploaded {} ({} bytes)",
                                remote, n
                            )));
                            let cwd = state.cwd.clone();
                            list_dir(state, &cwd, tx).await;
                        }
                        Err(err) => {
                            let _ = tx.send(SftpEvent::Error(format!("upload failed: {:#}", err)));
                        }
                    }
                }
                None => send_not_connected(tx),
            }
        }
        Command::Download { remote, local } => {
            match &state.connection {
                Some(conn) => {
                    let result = async {
                        let mut file = conn
                            .sftp
                            .open_with_flags(&remote, OpenFlags::READ)
                            .await?;
                        let mut bytes = Vec::new();
                        file.read_to_end(&mut bytes).await?;
                        tokio::fs::write(&local, &bytes).await?;
                        Ok::<_, anyhow::Error>(bytes.len())
                    }
                    .await;
                    match result {
                        Ok(n) => {
                            let _ = tx.send(SftpEvent::Status(format!(
                                "Downloaded {} ({} bytes)",
                                local, n
                            )));
                        }
                        Err(err) => {
                            let _ = tx.send(SftpEvent::Error(format!("download failed: {:#}", err)));
                        }
                    }
                }
                None => send_not_connected(tx),
            }
        }
        Command::Disconnect => {
            state.connection = None;
            state.cwd = "/".to_string();
            let _ = tx.send(SftpEvent::Status("Disconnected".to_string()));
        }
    }
}

fn send_not_connected(tx: &Sender<SftpEvent>) {
    let _ = tx.send(SftpEvent::Error("Not connected".to_string()));
}

async fn list_dir(state: &mut WorkerState, path: &str, tx: &Sender<SftpEvent>) {
    let sftp = match &state.connection {
        Some(conn) => &conn.sftp,
        None => {
            send_not_connected(tx);
            return;
        }
    };
    match sftp.read_dir(path).await {
        Ok(entries) => {
            let mut files = Vec::new();
            for entry in entries {
                let name = String::from_utf8_lossy(entry.file_name().as_bytes()).to_string();
                if name == "." || name == ".." {
                    continue;
                }
                let is_dir = entry.file_type().is_dir();
                let size = entry.metadata().len();
                let full_path = join_remote(path, &name);
                files.push(FileEntry {
                    name,
                    path: full_path,
                    is_dir,
                    size,
                });
            }
            files.sort_by(|a, b| match (a.is_dir, b.is_dir) {
                (true, false) => std::cmp::Ordering::Less,
                (false, true) => std::cmp::Ordering::Greater,
                _ => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
            });
            state.cwd = path.to_string();
            let _ = tx.send(SftpEvent::Listed {
                path: path.to_string(),
                entries: files,
            });
        }
        Err(err) => {
            let _ = tx.send(SftpEvent::Error(format!("ls failed: {}", err)));
        }
    }
}

fn worker(cmd_rx: Receiver<Command>, event_tx: Sender<SftpEvent>) {
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            let _ = event_tx.send(SftpEvent::Error(format!("runtime error: {}", err)));
            return;
        }
    };
    let mut state = WorkerState::default();
    loop {
        match cmd_rx.recv_timeout(Duration::from_millis(50)) {
            Ok(cmd) => rt.block_on(handle_command(&mut state, cmd, &event_tx)),
            Err(RecvTimeoutError::Timeout) => {
                if state.connection.as_ref().map(|c| c.ssh.is_closed()).unwrap_or(false) {
                    state.connection = None;
                    let _ = event_tx.send(SftpEvent::Error("SSH connection closed".to_string()));
                }
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}

#[derive(Clone)]
pub struct SftpClient {
    tx: Sender<Command>,
    rx: Receiver<SftpEvent>,
}

impl SftpClient {
    pub fn new() -> Self {
        let (tx, cmd_rx) = unbounded();
        let (event_tx, rx) = unbounded();
        std::thread::Builder::new()
            .name("zapterm-sftp".to_string())
            .spawn(move || worker(cmd_rx, event_tx))
            .expect("failed to spawn SFTP worker");
        Self { tx, rx }
    }

    pub fn send(&self, cmd: Command) {
        let _ = self.tx.send(cmd);
    }

    pub fn poll(&self) -> Vec<SftpEvent> {
        let mut events = Vec::new();
        loop {
            match self.rx.try_recv() {
                Ok(event) => events.push(event),
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }
        events
    }
}

pub struct SftpView {
    client: SftpClient,
    host_input: Entity<InputState>,
    user_input: Entity<InputState>,
    password_input: Entity<InputState>,
    path_input: Entity<InputState>,
    entries: Vec<FileEntry>,
    cwd: String,
    status: SharedString,
    connected: bool,
    focus_handle: FocusHandle,
}

impl SftpView {
    #[allow(dead_code)]
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::create(None, window, cx)
    }

    pub fn new_connected(config: SftpConfig, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::create(Some(config), window, cx)
    }

    fn create(
        initial: Option<SftpConfig>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = Self {
            client: SftpClient::new(),
            host_input: cx.new(|cx| InputState::new(window, cx).placeholder("Host")),
            user_input: cx.new(|cx| InputState::new(window, cx).placeholder("Username")),
            password_input: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Password")
                    .masked(true)
            }),
            path_input: cx.new(|cx| InputState::new(window, cx).placeholder("/remote/path")),
            entries: Vec::new(),
            cwd: "/".to_string(),
            status: "Not connected".into(),
            connected: false,
            focus_handle: cx.focus_handle(),
        };

        if let Some(config) = initial {
            view.client.send(Command::Connect(config));
            view.status = "Connecting...".into();
        }

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(50))
                    .await;
                let events = this
                    .update(cx, |view, _| view.client.poll())
                    .unwrap_or_default();
                if !events.is_empty() {
                    this.update(cx, |view, cx| {
                        for event in events {
                            view.handle_event(event);
                        }
                        cx.notify();
                    })
                    .ok();
                }
            }
        })
        .detach();

        view
    }

    fn handle_event(&mut self, event: SftpEvent) {
        match event {
            SftpEvent::Status(msg) => self.status = msg.into(),
            SftpEvent::Connected(cwd) => {
                self.connected = true;
                self.cwd = cwd;
                self.status = "Connected".into();
            }
            SftpEvent::Listed { path, entries } => {
                self.cwd = path;
                self.entries = entries;
                self.status = format!("{} items", self.entries.len()).into();
            }
            SftpEvent::Error(msg) => self.status = msg.into(),
        }
    }

    fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let host = self.host_input.read(cx).value().to_string();
        let username = self.user_input.read(cx).value().to_string();
        let password = self.password_input.read(cx).value().to_string();
        let port = 22u16;
        if host.trim().is_empty() || username.trim().is_empty() {
            self.status = "Host and username are required".into();
            return;
        }
        self.client.send(Command::Connect(SftpConfig {
            host,
            port,
            username,
            password,
        }));
        let _ = (window, cx);
    }

    fn navigate(&mut self, cx: &mut Context<Self>) {
        let path = self.path_input.read(cx).value().to_string();
        if !path.is_empty() {
            self.client.send(Command::List(path));
        }
    }

    fn go_up(&mut self) {
        let parent = if self.cwd == "/" {
            "/".to_string()
        } else {
            self.cwd.rsplit_once('/').map(|(p, _)| if p.is_empty() { "/" } else { p }).unwrap_or("/").to_string()
        };
        self.client.send(Command::List(parent));
    }
}

impl Focusable for SftpView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for SftpView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let connected = self.connected;
        let entries = self.entries.clone();
        let cwd = self.cwd.clone();

        div()
            .v_flex()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .gap_2()
            .p_3()
            .track_focus(&self.focus_handle)
            .child(
                div()
                    .text_lg()
                    .font_weight(gpui::FontWeight::BOLD)
                    .child("SFTP File Manager"),
            )
            .child(
                div()
                    .v_flex()
                    .gap_2()
                    .p_3()
                    .rounded(theme.radius_lg)
                    .bg(theme.muted)
                    .child(Input::new(&self.host_input))
                    .child(Input::new(&self.user_input))
                    .child(Input::new(&self.password_input))
                    .child(
                        div()
                            .h_flex()
                            .gap_2()
                            .child(
                                Button::new("sftp-connect")
                                    .primary()
                                    .label("Connect")
                                    .on_click(cx.listener(|this, _, window, cx| this.connect(window, cx))),
                            )
                            .child(
                                Button::new("sftp-disconnect")
                                    .ghost()
                                    .label("Disconnect")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.client.send(Command::Disconnect);
                                        this.connected = false;
                                        this.entries.clear();
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .h_flex()
                    .gap_2()
                    .child(Input::new(&self.path_input))
                    .child(
                        Button::new("sftp-go")
                            .label("Go")
                            .on_click(cx.listener(|this, _, _, cx| this.navigate(cx))),
                    )
                    .child(
                        Button::new("sftp-up")
                            .label("Up")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.go_up();
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .h_flex()
                    .gap_2()
                    .child(
                        Button::new("sftp-mkdir")
                            .label("New Folder")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.client.send(Command::Mkdir(join_remote(&this.cwd, "new_folder")));
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("sftp-upload")
                            .label("Upload")
                            .on_click(cx.listener(|this, _, _, cx| {
                                let path = this.path_input.read(cx).value().to_string();
                                let remote = join_remote(&path, &std::path::Path::new(&path)
                                    .file_name()
                                    .map(|n| n.to_string_lossy().to_string())
                                    .unwrap_or_else(|| "upload.bin".to_string()));
                                this.client.send(Command::Upload { local: path.clone(), remote });
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(format!("Status: {}", self.status)),
            )
            .child(
                div()
                    .id("sftp-file-list")
                    .flex_1()
                    .min_h(px(100.0))
                    .overflow_scroll()
                    .rounded(theme.radius_lg)
                    .border_1()
                    .border_color(theme.border)
                    .v_flex()
                    .when(!connected, |this| {
                        this.child(
                            div()
                                .p_4()
                                .text_color(theme.muted_foreground)
                                .child("Connect to an SFTP server to browse files."),
                        )
                    })
                    .children(entries.into_iter().enumerate().map(|(index, entry)| {
                        let name = entry.name.clone();
                        let path = entry.path.clone();
                        let click_name = name.clone();
                        let click_path = path.clone();
                        let download_path = path.clone();
                        let delete_path = path.clone();
                        let is_dir = entry.is_dir;
                        let size = entry.size;
                        let theme = theme.clone();
                        div()
                            .id(("sftp-entry", index))
                            .h_flex()
                            .gap_2()
                            .px_3()
                            .py_1()
                            .border_b_1()
                            .border_color(theme.border)
                            .hover(|style| style.bg(theme.accent.opacity(0.15)))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if is_dir {
                                    this.client.send(Command::List(click_path.clone()));
                                } else {
                                    this.status = format!("Selected {}", click_name).into();
                                }
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .w(px(20.0))
                                    .child(if is_dir { "[D]" } else { "[F]" }),
                            )
                            .child(div().flex_1().child(name))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(theme.muted_foreground)
                                    .child(format_size(size)),
                            )
                            .child(
                                Button::new(("sftp-download", index))
                                    .xsmall()
                                    .ghost()
                                    .label("Save")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let file_name = std::path::Path::new(&download_path)
                                            .file_name()
                                            .map(|n| n.to_string_lossy().to_string())
                                            .unwrap_or_else(|| "download.bin".to_string());
                                        let local = dirs_download().join(&file_name);
                                        this.client.send(Command::Download {
                                            remote: download_path.clone(),
                                            local: local.to_string_lossy().to_string(),
                                        });
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new(("sftp-delete", index))
                                    .xsmall()
                                    .ghost()
                                    .label("Del")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.client.send(Command::Remove(delete_path.clone()));
                                        cx.notify();
                                    })),
                            )
                    }))
            )
            .child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(cwd),
            )
    }
}

fn format_size(size: u64) -> String {
    if size < 1024 {
        format!("{} B", size)
    } else if size < 1024 * 1024 {
        format!("{:.1} KB", size as f64 / 1024.0)
    } else {
        format!("{:.1} MB", size as f64 / (1024.0 * 1024.0))
    }
}

fn dirs_download() -> std::path::PathBuf {
    #[cfg(windows)]
    {
        std::env::var("USERPROFILE")
            .map(|p| std::path::PathBuf::from(p).join("Downloads"))
            .unwrap_or_else(|_| std::path::PathBuf::from("."))
    }
    #[cfg(not(windows))]
    {
        std::env::var("HOME")
            .map(|p| std::path::PathBuf::from(p).join("Downloads"))
            .unwrap_or_else(|_| std::path::PathBuf::from("."))
    }
}
