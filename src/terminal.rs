use std::collections::BTreeMap;
use std::io::{IsTerminal, Write};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use crossterm::terminal;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use url::Url;

use crate::client::encode_path_segment;
use crate::config::RedactedSecret;
use crate::error::BoxFabError;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);

/// Options controlling an interactive WebSocket PTY session (`WS /v1/sandboxes/{id}/terminal`).
#[derive(Debug, Clone, Default)]
pub struct ShellOptions {
    pub cols: Option<u16>,
    pub rows: Option<u16>,
    pub cmd: Vec<String>,
    pub cwd: Option<String>,
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WsClientFrame {
    Auth {
        token: String,
        cols: u16,
        rows: u16,
        cmd: Vec<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        env: BTreeMap<String, String>,
    },
    Input {
        data_b64: String,
    },
    Resize {
        cols: u16,
        rows: u16,
    },
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WsServerFrame {
    Ready {
        #[allow(dead_code)]
        sandbox_id: String,
        #[allow(dead_code)]
        cols: u16,
        #[allow(dead_code)]
        rows: u16,
    },
    Output {
        data_b64: String,
    },
    Exit {
        exit_code: i32,
    },
    Error {
        message: String,
    },
}

/// RAII guard that enables raw terminal mode and unconditionally restores it on drop.
#[derive(Debug)]
struct RawModeGuard {
    active: bool,
}

impl RawModeGuard {
    fn enter_if_tty() -> Result<Self, BoxFabError> {
        if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
            terminal::enable_raw_mode().map_err(|err| {
                BoxFabError::Terminal(format!("failed to enable raw mode: {err}"))
            })?;
            Ok(Self { active: true })
        } else {
            Ok(Self { active: false })
        }
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = terminal::disable_raw_mode();
            let _ = std::io::stdout().flush();
        }
    }
}

/// Builds the WebSocket endpoint URL (`wss://<rack>/v1/sandboxes/{id}/terminal`).
pub fn build_terminal_ws_url(rack_url: &str, sandbox_id: &str) -> Result<String, BoxFabError> {
    let parsed = Url::parse(rack_url)
        .map_err(|err| BoxFabError::Config(format!("invalid rack URL `{rack_url}`: {err}")))?;
    let ws_scheme = match parsed.scheme() {
        "https" => "wss",
        "http" => "ws",
        other => {
            return Err(BoxFabError::Config(format!(
                "unsupported rack URL scheme `{other}`"
            )));
        }
    };
    let host = parsed
        .host_str()
        .ok_or_else(|| BoxFabError::Config(format!("rack URL `{rack_url}` has no host")))?;
    let authority = match parsed.port() {
        Some(p) => format!("{host}:{p}"),
        None => host.to_owned(),
    };
    let clean_path = parsed.path().trim_end_matches('/');
    let encoded_id = encode_path_segment(sandbox_id, "sandbox_id")?;
    Ok(format!(
        "{ws_scheme}://{authority}{clean_path}/v1/sandboxes/{encoded_id}/terminal"
    ))
}

/// Resolves initial PTY dimensions from explicit flags, local terminal size, or `80x24` defaults.
pub fn resolve_initial_dimensions(cols: Option<u16>, rows: Option<u16>) -> (u16, u16) {
    let detected = terminal::size().ok();
    let final_cols = cols
        .or_else(|| detected.map(|(c, _)| c))
        .unwrap_or(80)
        .max(1);
    let final_rows = rows
        .or_else(|| detected.map(|(_, r)| r))
        .unwrap_or(24)
        .max(1);
    (final_cols, final_rows)
}

/// Connects to `WS /v1/sandboxes/{id}/terminal`, enters raw terminal mode when attached to a TTY,
/// bridges stdin/stdout and resize events, and returns the remote process exit code.
pub async fn run_interactive_shell(
    rack_url: &str,
    api_key: &RedactedSecret,
    sandbox_id: &str,
    options: ShellOptions,
) -> Result<i32, BoxFabError> {
    let (cols, rows) = resolve_initial_dimensions(options.cols, options.rows);
    let is_tty = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();

    let (resize_tx, resize_rx) = mpsc::channel::<(u16, u16)>(16);

    #[cfg(unix)]
    let resize_task = if is_tty {
        let tx = resize_tx.clone();
        Some(tokio::spawn(async move {
            use tokio::signal::unix::{SignalKind, signal};
            if let Ok(mut sigwinch) = signal(SignalKind::window_change()) {
                while sigwinch.recv().await.is_some() {
                    if let Ok((c, r)) = terminal::size()
                        && tx.send((c.max(1), r.max(1))).await.is_err()
                    {
                        break;
                    }
                }
            }
        }))
    } else {
        None
    };

    #[cfg(unix)]
    let result = {
        let _raw_guard = RawModeGuard::enter_if_tty()?;
        let stdin = tokio::io::stdin();
        let stdout = tokio::io::stdout();
        run_pty_session_over_io(
            rack_url, api_key, sandbox_id, cols, rows, options, stdin, stdout, resize_rx,
        )
        .await
    };

    #[cfg(unix)]
    if let Some(task) = resize_task {
        task.abort();
    }

    #[cfg(not(unix))]
    let result = if is_tty {
        let _raw_guard = RawModeGuard::enter_if_tty()?;
        run_windows_tty_pty_session(rack_url, api_key, sandbox_id, cols, rows, options).await
    } else {
        let stdin = tokio::io::stdin();
        let stdout = tokio::io::stdout();
        run_pty_session_over_io(
            rack_url, api_key, sandbox_id, cols, rows, options, stdin, stdout, resize_rx,
        )
        .await
    };

    drop(resize_tx);
    result
}

/// Core protocol-exact WebSocket PTY driver tested directly against mock WebSocket servers.
#[allow(clippy::too_many_arguments)]
pub async fn run_pty_session_over_io<R, W>(
    rack_url: &str,
    api_key: &RedactedSecret,
    sandbox_id: &str,
    cols: u16,
    rows: u16,
    options: ShellOptions,
    mut input: R,
    mut output: W,
    mut resize_rx: mpsc::Receiver<(u16, u16)>,
) -> Result<i32, BoxFabError>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let ws_url = build_terminal_ws_url(rack_url, sandbox_id)?;

    let (ws_stream, _) =
        tokio::time::timeout(HANDSHAKE_TIMEOUT, tokio_tungstenite::connect_async(&ws_url))
            .await
            .map_err(|_| {
                BoxFabError::Terminal("timed out connecting to terminal WebSocket".to_owned())
            })?
            .map_err(|err| BoxFabError::Terminal(format!("WebSocket connection failed: {err}")))?;

    let (mut ws_write, mut ws_read) = ws_stream.split();

    // Send first-frame JSON auth matching the BoxFab Native API and SDKs.
    let auth_frame = WsClientFrame::Auth {
        token: api_key.expose().to_owned(),
        cols: cols.max(1),
        rows: rows.max(1),
        cmd: options.cmd,
        cwd: options.cwd,
        env: options.env,
    };
    let auth_text = serde_json::to_string(&auth_frame)
        .map_err(|err| BoxFabError::Terminal(format!("failed to encode auth frame: {err}")))?;
    ws_write
        .send(Message::Text(auth_text.into()))
        .await
        .map_err(|err| BoxFabError::Terminal(format!("failed to send auth frame: {err}")))?;

    // Await initial `ready` frame from the rack terminal server.
    wait_for_ready(&mut ws_read, &mut ws_write).await?;

    let mut read_buf = [0u8; 4096];
    let mut stdin_closed = false;

    loop {
        tokio::select! {
            biased;
            ws_item = ws_read.next() => {
                match ws_item {
                    Some(Ok(Message::Text(text))) => {
                        let parsed: WsServerFrame = serde_json::from_str(&text).map_err(|err| {
                            BoxFabError::Terminal(format!("invalid terminal server frame: {err}"))
                        })?;
                        match parsed {
                            WsServerFrame::Output { data_b64 } => {
                                let bytes = BASE64_STANDARD.decode(data_b64.as_bytes()).map_err(|err| {
                                    BoxFabError::Terminal(format!("invalid base64 terminal output: {err}"))
                                })?;
                                output.write_all(&bytes).await?;
                                output.flush().await?;
                            }
                            WsServerFrame::Exit { exit_code } => {
                                let _ = ws_write.send(Message::Close(None)).await;
                                return Ok(exit_code);
                            }
                            WsServerFrame::Error { message } => {
                                return Err(BoxFabError::Terminal(message));
                            }
                            WsServerFrame::Ready { .. } => {}
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        let _ = ws_write.send(Message::Pong(payload)).await;
                    }
                    Some(Ok(Message::Close(_))) | None => {
                        return Ok(0);
                    }
                    Some(Ok(Message::Pong(_) | Message::Binary(_) | Message::Frame(_))) => {}
                    Some(Err(err)) => {
                        return Err(BoxFabError::Terminal(format!("terminal WebSocket error: {err}")));
                    }
                }
            }
            Some((new_cols, new_rows)) = resize_rx.recv() => {
                let resize_frame = WsClientFrame::Resize {
                    cols: new_cols.max(1),
                    rows: new_rows.max(1),
                };
                if let Ok(text) = serde_json::to_string(&resize_frame)
                    && ws_write.send(Message::Text(text.into())).await.is_err()
                {
                    return Ok(0);
                }
            }
            read_res = input.read(&mut read_buf), if !stdin_closed => {
                match read_res {
                    Ok(0) => {
                        stdin_closed = true;
                    }
                    Ok(n) => {
                        let frame = WsClientFrame::Input {
                            data_b64: BASE64_STANDARD.encode(&read_buf[..n]),
                        };
                        let text = serde_json::to_string(&frame).map_err(|err| {
                            BoxFabError::Terminal(format!("failed to encode input frame: {err}"))
                        })?;
                        if ws_write.send(Message::Text(text.into())).await.is_err() {
                            return Ok(0);
                        }
                    }
                    Err(err) => {
                        return Err(BoxFabError::Io(err));
                    }
                }
            }
        }
    }
}

#[cfg(not(unix))]
async fn run_windows_tty_pty_session(
    rack_url: &str,
    api_key: &RedactedSecret,
    sandbox_id: &str,
    cols: u16,
    rows: u16,
    options: ShellOptions,
) -> Result<i32, BoxFabError> {
    use crossterm::event::{Event, EventStream};

    let ws_url = build_terminal_ws_url(rack_url, sandbox_id)?;
    let (ws_stream, _) =
        tokio::time::timeout(HANDSHAKE_TIMEOUT, tokio_tungstenite::connect_async(&ws_url))
            .await
            .map_err(|_| {
                BoxFabError::Terminal("timed out connecting to terminal WebSocket".to_owned())
            })?
            .map_err(|err| BoxFabError::Terminal(format!("WebSocket connection failed: {err}")))?;

    let (mut ws_write, mut ws_read) = ws_stream.split();

    let auth_frame = WsClientFrame::Auth {
        token: api_key.expose().to_owned(),
        cols: cols.max(1),
        rows: rows.max(1),
        cmd: options.cmd,
        cwd: options.cwd,
        env: options.env,
    };
    let auth_text = serde_json::to_string(&auth_frame)
        .map_err(|err| BoxFabError::Terminal(format!("failed to encode auth frame: {err}")))?;
    ws_write
        .send(Message::Text(auth_text.into()))
        .await
        .map_err(|err| BoxFabError::Terminal(format!("failed to send auth frame: {err}")))?;

    wait_for_ready(&mut ws_read, &mut ws_write).await?;

    let mut stdout = tokio::io::stdout();
    let mut events = EventStream::new();

    loop {
        tokio::select! {
            biased;
            ws_item = ws_read.next() => {
                match ws_item {
                    Some(Ok(Message::Text(text))) => {
                        let parsed: WsServerFrame = serde_json::from_str(&text).map_err(|err| {
                            BoxFabError::Terminal(format!("invalid terminal server frame: {err}"))
                        })?;
                        match parsed {
                            WsServerFrame::Output { data_b64 } => {
                                let bytes = BASE64_STANDARD.decode(data_b64.as_bytes()).map_err(|err| {
                                    BoxFabError::Terminal(format!("invalid base64 terminal output: {err}"))
                                })?;
                                stdout.write_all(&bytes).await?;
                                stdout.flush().await?;
                            }
                            WsServerFrame::Exit { exit_code } => {
                                let _ = ws_write.send(Message::Close(None)).await;
                                return Ok(exit_code);
                            }
                            WsServerFrame::Error { message } => {
                                return Err(BoxFabError::Terminal(message));
                            }
                            WsServerFrame::Ready { .. } => {}
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        let _ = ws_write.send(Message::Pong(payload)).await;
                    }
                    Some(Ok(Message::Close(_))) | None => return Ok(0),
                    Some(Ok(_)) => {}
                    Some(Err(err)) => {
                        return Err(BoxFabError::Terminal(format!("terminal WebSocket error: {err}")));
                    }
                }
            }
            ev = events.next() => {
                match ev {
                    Some(Ok(Event::Resize(c, r))) => {
                        let frame = WsClientFrame::Resize {
                            cols: c.max(1),
                            rows: r.max(1),
                        };
                        if let Ok(text) = serde_json::to_string(&frame) {
                            let _ = ws_write.send(Message::Text(text.into())).await;
                        }
                    }
                    Some(Ok(Event::Key(key))) => {
                        if let Some(bytes) = key_event_to_bytes(&key) {
                            let frame = WsClientFrame::Input {
                                data_b64: BASE64_STANDARD.encode(&bytes),
                            };
                            if let Ok(text) = serde_json::to_string(&frame)
                                && ws_write.send(Message::Text(text.into())).await.is_err()
                            {
                                return Ok(0);
                            }
                        }
                    }
                    Some(Ok(_)) => {}
                    Some(Err(err)) => return Err(BoxFabError::Io(err)),
                    None => return Ok(0),
                }
            }
        }
    }
}

async fn wait_for_ready<S, K>(ws_read: &mut S, ws_write: &mut K) -> Result<(), BoxFabError>
where
    S: futures_util::Stream<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
    K: futures_util::Sink<Message, Error = tokio_tungstenite::tungstenite::Error> + Unpin,
{
    tokio::time::timeout(HANDSHAKE_TIMEOUT, async {
        while let Some(item) = ws_read.next().await {
            match item {
                Ok(Message::Text(text)) => {
                    let parsed: WsServerFrame = serde_json::from_str(&text).map_err(|err| {
                        BoxFabError::Terminal(format!("invalid terminal handshake frame: {err}"))
                    })?;
                    match parsed {
                        WsServerFrame::Ready { .. } => return Ok(()),
                        WsServerFrame::Error { message } => {
                            return Err(BoxFabError::Terminal(message));
                        }
                        other => {
                            return Err(BoxFabError::Terminal(format!(
                                "unexpected terminal frame before ready: {other:?}"
                            )));
                        }
                    }
                }
                Ok(Message::Ping(payload)) => {
                    let _ = ws_write.send(Message::Pong(payload)).await;
                }
                Ok(Message::Close(_)) => {
                    return Err(BoxFabError::Terminal(
                        "terminal WebSocket closed before ready handshake".to_owned(),
                    ));
                }
                Ok(_) => {}
                Err(err) => {
                    return Err(BoxFabError::Terminal(format!(
                        "terminal WebSocket error during handshake: {err}"
                    )));
                }
            }
        }
        Err(BoxFabError::Terminal(
            "terminal WebSocket ended before ready handshake".to_owned(),
        ))
    })
    .await
    .map_err(|_| {
        BoxFabError::Terminal("timed out waiting for terminal ready handshake".to_owned())
    })?
}

/// Translates a `crossterm` [`KeyEvent`] into raw VT100/ANSI bytes for remote PTY delivery.
pub fn key_event_to_bytes(key: &KeyEvent) -> Option<Vec<u8>> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);

    let mut bytes = match key.code {
        KeyCode::Char(c) if ctrl => {
            let lower = c.to_ascii_lowercase();
            if lower.is_ascii_lowercase() {
                vec![(lower as u8) - b'a' + 1]
            } else if c == '[' {
                vec![0x1b]
            } else if c == '\\' {
                vec![0x1c]
            } else if c == ']' {
                vec![0x1d]
            } else if c == ' ' {
                vec![0x00]
            } else {
                let mut buf = [0u8; 4];
                c.encode_utf8(&mut buf).as_bytes().to_vec()
            }
        }
        KeyCode::Char(c) => {
            let mut buf = [0u8; 4];
            c.encode_utf8(&mut buf).as_bytes().to_vec()
        }
        KeyCode::Enter => vec![b'\r'],
        KeyCode::Backspace => vec![0x7f],
        KeyCode::Tab => vec![b'\t'],
        KeyCode::BackTab => b"\x1b[Z".to_vec(),
        KeyCode::Esc => vec![0x1b],
        KeyCode::Up => b"\x1b[A".to_vec(),
        KeyCode::Down => b"\x1b[B".to_vec(),
        KeyCode::Right => b"\x1b[C".to_vec(),
        KeyCode::Left => b"\x1b[D".to_vec(),
        KeyCode::Home => b"\x1b[H".to_vec(),
        KeyCode::End => b"\x1b[F".to_vec(),
        KeyCode::PageUp => b"\x1b[5~".to_vec(),
        KeyCode::PageDown => b"\x1b[6~".to_vec(),
        KeyCode::Delete => b"\x1b[3~".to_vec(),
        KeyCode::Insert => b"\x1b[2~".to_vec(),
        _ => return None,
    };

    if alt {
        bytes.insert(0, 0x1b);
    }
    Some(bytes)
}

/// Reads a secret interactively from a TTY with characters masked (never echoed).
pub fn read_masked_secret(prompt: &str) -> Result<RedactedSecret, BoxFabError> {
    if !std::io::stdin().is_terminal() {
        return Err(BoxFabError::InvalidArgument(
            "stdin is not a terminal; supply the secret via stdin flag".to_owned(),
        ));
    }

    let mut stderr = std::io::stderr();
    write!(stderr, "{prompt}")?;
    stderr.flush()?;

    let _guard = RawModeGuard::enter_if_tty()?;
    let mut value = String::new();

    loop {
        if let crossterm::event::Event::Key(key) = crossterm::event::read()? {
            match key.code {
                KeyCode::Enter => {
                    write!(stderr, "\r\n")?;
                    stderr.flush()?;
                    break;
                }
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    write!(stderr, "\r\n")?;
                    stderr.flush()?;
                    return Err(BoxFabError::InvalidArgument("aborted by user".to_owned()));
                }
                KeyCode::Backspace => {
                    if value.pop().is_some() {
                        write!(stderr, "\x08 \x08")?;
                        stderr.flush()?;
                    }
                }
                KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    value.push(c);
                    write!(stderr, "*")?;
                    stderr.flush()?;
                }
                _ => {}
            }
        }
    }

    Ok(RedactedSecret::new(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_wss_and_ws_terminal_urls() {
        assert_eq!(
            build_terminal_ws_url("https://us-west-1.boxfab.dev/", "sb-019abc").unwrap(),
            "wss://us-west-1.boxfab.dev/v1/sandboxes/sb-019abc/terminal"
        );
        assert_eq!(
            build_terminal_ws_url("http://127.0.0.1:9090", "sb-local").unwrap(),
            "ws://127.0.0.1:9090/v1/sandboxes/sb-local/terminal"
        );
    }

    #[test]
    fn translates_control_and_arrow_keys() {
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert_eq!(key_event_to_bytes(&ctrl_c), Some(vec![0x03]));

        let ctrl_d = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL);
        assert_eq!(key_event_to_bytes(&ctrl_d), Some(vec![0x04]));

        let up = KeyEvent::new(KeyCode::Up, KeyModifiers::NONE);
        assert_eq!(key_event_to_bytes(&up), Some(b"\x1b[A".to_vec()));

        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(key_event_to_bytes(&enter), Some(vec![b'\r']));
    }
}
