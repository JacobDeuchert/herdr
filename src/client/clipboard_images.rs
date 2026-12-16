use std::path::PathBuf;

use tracing::{info, warn};

#[cfg(windows)]
use crate::protocol::ClientInputEvent;
use crate::protocol::MAX_CLIPBOARD_IMAGE_PAYLOAD;
use crate::protocol::{ClientClipboardImageTarget, ClientMessage};

use super::{write_to_server, ClientError};

/// Return true when the shortcut is consumed, including an empty clipboard
/// in text mode. Otherwise let the original key reach the remote application.
pub(super) fn bridge_clipboard_shortcut(
    stream: &mut impl super::ClientMessageSink,
    target: ClientClipboardImageTarget,
    allow_text: bool,
    read_image: impl FnOnce() -> Option<crate::platform::ClipboardImage>,
    read_text: impl FnOnce() -> Option<String>,
) -> Result<bool, ClientError> {
    use crate::protocol::ClientPaneInputEvent::Paste;

    if let Some(image) = read_image() {
        write_remote_image_to_server(stream, target, image, "clipboard paste")?;
        return Ok(true);
    }
    if !allow_text {
        return Ok(false);
    }
    let Some(mut text) = read_text() else {
        return Ok(true);
    };
    // Clipboard content must not terminate bracketed paste and inject keys.
    text.retain(|c| c != '\x1b' && c != '\u{9b}');
    if text.is_empty() {
        return Ok(true);
    }
    let message = match target {
        ClientClipboardImageTarget::Pane(pane_id) => ClientMessage::ClientShellPaneInput {
            pane_id,
            events: vec![Paste(text)],
        },
        ClientClipboardImageTarget::Popup(terminal_id) => ClientMessage::ClientShellPopupInput {
            terminal_id,
            events: vec![Paste(text)],
        },
        ClientClipboardImageTarget::DirectTerminal => ClientMessage::Input {
            data: format!("\x1b[200~{text}\x1b[201~").into_bytes(),
        },
    };
    write_to_server(stream, &message).map_err(ClientError::ConnectionLost)?;
    Ok(true)
}

pub(super) fn write_remote_image_to_server(
    stream: &mut impl super::ClientMessageSink,
    target: ClientClipboardImageTarget,
    image: crate::platform::ClipboardImage,
    source: &'static str,
) -> Result<(), ClientError> {
    if image.bytes.len() > MAX_CLIPBOARD_IMAGE_PAYLOAD {
        warn!(
            bytes = image.bytes.len(),
            max = MAX_CLIPBOARD_IMAGE_PAYLOAD,
            source,
            "local image is too large to bridge"
        );
        return Ok(());
    }

    info!(
        bytes = image.bytes.len(),
        extension = image.extension,
        source,
        "bridging local image to remote server"
    );
    write_to_server(
        stream,
        &ClientMessage::ClipboardImage {
            target,
            extension: image.extension.to_owned(),
            data: image.bytes,
        },
    )
    .map_err(ClientError::ConnectionLost)
}

pub(super) fn client_remote_image_paste_key(
    config: &crate::config::Config,
) -> Option<(crossterm::event::KeyCode, crossterm::event::KeyModifiers)> {
    match config.remote_image_paste_key() {
        Ok(key) => key,
        Err(diagnostic) => {
            warn!(diagnostic = %diagnostic, "local remote image paste key config diagnostic");
            None
        }
    }
}

pub(super) fn endpoint_accepts_local_images(
    remote_client_process: bool,
    endpoint_id: &super::endpoint::ClientEndpointId,
    active_surface_available: bool,
) -> bool {
    active_surface_available && (remote_client_process || !endpoint_id.is_local())
}

#[cfg(unix)]
pub(super) fn should_bridge_clipboard_image_paste(
    data: &[u8],
    is_remote_client: bool,
    remote_image_paste_key: Option<(crossterm::event::KeyCode, crossterm::event::KeyModifiers)>,
) -> bool {
    if !is_remote_client {
        return false;
    }
    if data == b"\x1b[200~\x1b[201~" {
        return true;
    }

    let Some(remote_image_paste_key) = remote_image_paste_key else {
        return false;
    };

    let events = crate::raw_input::parse_framed_input(data);
    matches!(
        events.as_slice(),
        [crate::raw_input::RawInputEvent::Key(key)]
            if key.kind == crossterm::event::KeyEventKind::Press
                && crate::config::terminal_key_matches_combo(key, remote_image_paste_key)
    )
}

#[cfg(windows)]
pub(super) fn should_bridge_clipboard_image_events(
    events: &[ClientInputEvent],
    is_remote_client: bool,
    remote_image_paste_key: Option<(crossterm::event::KeyCode, crossterm::event::KeyModifiers)>,
) -> bool {
    if !is_remote_client {
        return false;
    }
    if matches!(events, [ClientInputEvent::Paste { text }] if text.is_empty()) {
        return true;
    }

    let Some(remote_image_paste_key) = remote_image_paste_key else {
        return false;
    };
    matches!(
        events,
        [event]
            if matches!(
                event.to_raw_input_event(),
                crate::raw_input::RawInputEvent::Key(key)
                    if key.kind == crossterm::event::KeyEventKind::Press
                        && crate::config::terminal_key_matches_combo(
                            &key,
                            remote_image_paste_key,
                        )
            )
    )
}

#[cfg(unix)]
pub(super) fn read_image_file_from_terminal_drop(
    data: &[u8],
    is_remote_client: bool,
) -> Option<crate::platform::ClipboardImage> {
    let (path, extension) = image_path_from_terminal_drop(data, is_remote_client)?;
    read_image_file(path, extension)
}

#[cfg(windows)]
pub(super) fn read_image_file_from_client_events(
    events: &[ClientInputEvent],
    is_remote_client: bool,
) -> Option<crate::platform::ClipboardImage> {
    let [ClientInputEvent::Paste { text }] = events else {
        return None;
    };
    let text = normalized_terminal_drop_text(text)?;
    let (path, extension) =
        image_path_from_drop_text(strip_matching_path_quotes(text), is_remote_client)?;
    read_image_file(path, extension)
}

fn read_image_file(
    path: PathBuf,
    extension: &'static str,
) -> Option<crate::platform::ClipboardImage> {
    let metadata = std::fs::metadata(&path).ok()?;
    if !metadata.is_file() {
        return None;
    }

    let file = std::fs::File::open(&path).ok()?;
    let bytes =
        match crate::platform::read_limited_reader(file, MAX_CLIPBOARD_IMAGE_PAYLOAD).ok()? {
            crate::platform::LimitedRead::Complete(bytes) => bytes,
            crate::platform::LimitedRead::Empty => return None,
            crate::platform::LimitedRead::Oversized => {
                warn!(
                    max = MAX_CLIPBOARD_IMAGE_PAYLOAD,
                    "local image file drop is too large to bridge"
                );
                return None;
            }
        };

    Some(crate::platform::ClipboardImage { bytes, extension })
}

#[cfg(unix)]
pub(super) fn image_path_from_terminal_drop(
    data: &[u8],
    is_remote_client: bool,
) -> Option<(PathBuf, &'static str)> {
    let bytes = bracketed_paste_payload(data).unwrap_or(data);
    let text = std::str::from_utf8(bytes).ok()?;
    let text = normalized_terminal_drop_text(text)?;
    let text = unescape_terminal_drop_path(strip_matching_path_quotes(text));
    image_path_from_drop_text(&text, is_remote_client)
}

fn normalized_terminal_drop_text(text: &str) -> Option<&str> {
    let text = text.trim_end_matches(['\r', '\n']);
    (!text.is_empty() && !text.contains(['\r', '\n'])).then_some(text)
}

fn image_path_from_drop_text(
    text: &str,
    is_remote_client: bool,
) -> Option<(PathBuf, &'static str)> {
    if !is_remote_client {
        return None;
    }
    let path = PathBuf::from(text);
    if !path.is_absolute() {
        return None;
    }
    let extension = recognized_image_extension(path.extension()?.to_str()?)?;
    Some((path, extension))
}

#[cfg(unix)]
fn bracketed_paste_payload(data: &[u8]) -> Option<&[u8]> {
    const START: &[u8] = b"\x1b[200~";
    const END: &[u8] = b"\x1b[201~";
    data.strip_prefix(START)?.strip_suffix(END)
}

fn strip_matching_path_quotes(text: &str) -> &str {
    if text.len() < 2 {
        return text;
    }

    let bytes = text.as_bytes();
    match (bytes.first(), bytes.last()) {
        (Some(b'\''), Some(b'\'')) | (Some(b'"'), Some(b'"')) => &text[1..text.len() - 1],
        _ => text,
    }
}

#[cfg(unix)]
fn unescape_terminal_drop_path(text: &str) -> String {
    let mut unescaped = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(escaped) = chars.next() {
                unescaped.push(escaped);
            } else {
                unescaped.push(ch);
            }
        } else {
            unescaped.push(ch);
        }
    }
    unescaped
}

fn recognized_image_extension(extension: &str) -> Option<&'static str> {
    if extension.eq_ignore_ascii_case("png") {
        Some("png")
    } else if extension.eq_ignore_ascii_case("jpg") || extension.eq_ignore_ascii_case("jpeg") {
        Some("jpg")
    } else if extension.eq_ignore_ascii_case("gif") {
        Some("gif")
    } else if extension.eq_ignore_ascii_case("webp") {
        Some("webp")
    } else if extension.eq_ignore_ascii_case("bmp") {
        Some("bmp")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::ClientClipboardImageTarget::{DirectTerminal, Pane, Popup};
    use crate::protocol::ClientPaneInputEvent::Paste;

    #[derive(Default)]
    struct Sink(Vec<ClientMessage>);

    impl crate::client::ClientMessageSink for Sink {
        fn send_client_message(&mut self, message: &ClientMessage) -> std::io::Result<()> {
            self.0.push(message.clone());
            Ok(())
        }
    }

    #[test]
    fn clipboard_shortcut_only_reads_text_on_opted_in_image_miss() {
        let mut sink = Sink::default();
        let never = || panic!("unexpected text read");
        assert!(
            !bridge_clipboard_shortcut(&mut sink, DirectTerminal, false, || None, never).unwrap()
        );
        assert!(
            bridge_clipboard_shortcut(&mut sink, DirectTerminal, true, || None, || None).unwrap()
        );
        assert!(sink.0.is_empty());

        let image = || {
            Some(crate::platform::ClipboardImage {
                bytes: vec![1],
                extension: "png",
            })
        };
        assert!(bridge_clipboard_shortcut(&mut sink, DirectTerminal, true, image, never).unwrap());
        assert!(matches!(
            sink.0.as_slice(),
            [ClientMessage::ClipboardImage { .. }]
        ));
    }

    #[test]
    fn clipboard_text_is_one_paste_for_each_remote_target() {
        let mut sink = Sink::default();
        let text = "  Grüße\nsecond line\n";
        for target in [Pane("p".into()), Popup("t".into()), DirectTerminal] {
            assert!(bridge_clipboard_shortcut(
                &mut sink,
                target,
                true,
                || None,
                || Some(text.into())
            )
            .unwrap());
        }
        assert_eq!(
            sink.0,
            vec![
                ClientMessage::ClientShellPaneInput {
                    pane_id: "p".into(),
                    events: vec![Paste(text.into())]
                },
                ClientMessage::ClientShellPopupInput {
                    terminal_id: "t".into(),
                    events: vec![Paste(text.into())]
                },
                ClientMessage::Input {
                    data: format!("\x1b[200~{text}\x1b[201~").into_bytes()
                },
            ]
        );
    }

    #[test]
    fn clipboard_text_cannot_end_direct_paste_early() {
        let mut sink = Sink::default();
        bridge_clipboard_shortcut(
            &mut sink,
            DirectTerminal,
            true,
            || None,
            || Some("a\x1b[201~b".into()),
        )
        .unwrap();
        assert_eq!(
            sink.0,
            vec![ClientMessage::Input {
                data: b"\x1b[200~a[201~b\x1b[201~".to_vec()
            }]
        );
    }
}
