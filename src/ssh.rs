use std::sync::Arc;

use alacritty_terminal::{
    term::{Config as TermConfig, Term},
    vte::ansi::Processor,
};
use anyhow::Result;
use crossbeam_channel::{unbounded, Receiver};
use russh::client::{Config as SshConfig, Handler};
use russh::keys::PublicKeyOrCertificate;
use russh::ChannelMsg;

use crate::host::HostConfig;
use crate::terminal::{TermDimensions, TermListener};

enum SshCommand {
    Write(Vec<u8>),
    Resize(u16, u16),
}

struct SshHandler;

impl Handler for SshHandler {
    type Error = anyhow::Error;

    async fn check_server_key(
        &mut self,
        _key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        Ok(true)
    }
}

pub struct SshTerminal {
    term: Term<TermListener>,
    parser: Processor,
    cmd_tx: tokio::sync::mpsc::UnboundedSender<SshCommand>,
    output_rx: Receiver<Vec<u8>>,
    wake_rx: Receiver<()>,
    response_rx: Receiver<String>,
    shared_size: std::sync::Arc<std::sync::Mutex<(u16, u16)>>,
    cols: usize,
    rows: usize,
}

impl SshTerminal {
    pub fn new(config: HostConfig, cols: usize, rows: usize) -> Result<Self> {
        let (wake_tx, wake_rx) = unbounded();
        let (response_tx, response_rx) = unbounded();
        let shared_size = std::sync::Arc::new(std::sync::Mutex::new((cols as u16, rows as u16)));
        let dims = TermDimensions {
            columns: cols,
            lines: rows,
        };
        let term = Term::new(
            TermConfig::default(),
            &dims,
            TermListener {
                wake_tx,
                response_tx,
                size: shared_size.clone(),
            },
        );
        let parser = Processor::new();

        let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let (output_tx, output_rx) = unbounded();

        let name = config.name.clone();
        std::thread::Builder::new()
            .name(format!("zapterm-ssh-{}", name))
            .spawn(move || worker(config, cols, rows, cmd_rx, output_tx))?;

        Ok(Self {
            term,
            parser,
            cmd_tx,
            output_rx,
            wake_rx,
            response_rx,
            shared_size,
            cols,
            rows,
        })
    }

    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        while let Ok(bytes) = self.output_rx.try_recv() {
            self.parser.advance(&mut self.term, &bytes);
            changed = true;
        }
        while let Ok(response) = self.response_rx.try_recv() {
            let _ = self.cmd_tx.send(SshCommand::Write(response.into_bytes()));
        }
        while self.wake_rx.try_recv().is_ok() {
            changed = true;
        }
        changed
    }

    pub fn write(&self, bytes: &[u8]) {
        let _ = self.cmd_tx.send(SshCommand::Write(bytes.to_vec()));
    }

    pub fn resize(&mut self, cols: usize, rows: usize) -> bool {
        if cols == self.cols && rows == self.rows {
            return false;
        }
        self.cols = cols;
        self.rows = rows;
        if let Ok(mut shared) = self.shared_size.lock() {
            *shared = (cols as u16, rows as u16);
        }
        let size = TermDimensions {
            columns: cols,
            lines: rows,
        };
        self.term.resize(size);
        let _ = self
            .cmd_tx
            .send(SshCommand::Resize(cols as u16, rows as u16));
        true
    }

    pub fn term(&self) -> &Term<TermListener> {
        &self.term
    }

    pub fn dimensions(&self) -> (usize, usize) {
        (self.cols, self.rows)
    }
}

fn worker(
    config: HostConfig,
    cols: usize,
    rows: usize,
    mut cmd_rx: tokio::sync::mpsc::UnboundedReceiver<SshCommand>,
    output_tx: crossbeam_channel::Sender<Vec<u8>>,
) {
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            let _ = output_tx.send(format!("\r\n[ZapTerm] runtime error: {}\r\n", err).into_bytes());
            return;
        }
    };

    rt.block_on(async move {
        let result = async {
            let mut ssh = russh::client::connect(
                Arc::new(SshConfig::default()),
                (config.host.as_str(), config.port),
                SshHandler,
            )
            .await?;
            let auth = ssh
                .authenticate_password(&config.username, &config.password)
                .await?;
            if !auth.success() {
                anyhow::bail!("authentication failed");
            }

            let channel = ssh.channel_open_session().await?;
            channel
                .request_pty(
                    false,
                    "xterm-256color",
                    cols as u32,
                    rows as u32,
                    0,
                    0,
                    &[],
                )
                .await?;
            channel.request_shell(true).await?;

            let (mut reader, writer) = channel.split();

            loop {
                tokio::select! {
                    msg = reader.wait() => {
                        match msg {
                            Some(ChannelMsg::Data { data }) => {
                                if output_tx.send(data.to_vec()).is_err() { break; }
                            }
                            Some(ChannelMsg::ExtendedData { data, .. }) => {
                                if output_tx.send(data.to_vec()).is_err() { break; }
                            }
                            Some(ChannelMsg::Close) | None => break,
                            _ => {}
                        }
                    }
                    cmd = cmd_rx.recv() => {
                        match cmd {
                            Some(SshCommand::Write(data)) => {
                                writer.data(&data[..]).await?;
                            }
                            Some(SshCommand::Resize(c, r)) => {
                                writer.window_change(c as u32, r as u32, 0, 0).await?;
                            }
                            None => break,
                        }
                    }
                }
            }
            Ok::<_, anyhow::Error>(())
        }
        .await;

        if let Err(err) = result {
            let _ = output_tx.send(
                format!("\r\n[ZapTerm] SSH error: {}\r\n", err).into_bytes(),
            );
        }
    });
}
