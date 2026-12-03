use serde::Serialize;
use std::fmt;

/// Strips ANSI / VT100 terminal escape sequences (CSI, OSC, DCS/APC/PM/SOS, 2-byte ESC,
/// and 8-bit CSI `\u{009B}`) so raw color codes like `\x1b[31m` never reach GUI error dialogs.
pub fn strip_ansi_escapes(input: &str) -> String {
    if !input.contains('\x1b') && !input.contains('\u{009b}') {
        return input.to_string();
    }

    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        match ch {
            '\x1b' => match chars.peek().copied() {
                // CSI: ESC [ <params 0x30..=0x3F>* <intermediates 0x20..=0x2F>* <final 0x40..=0x7E>
                Some('[') => {
                    chars.next();
                    consume_csi(&mut chars);
                }
                // OSC: ESC ] ... (BEL | ST)
                Some(']') => {
                    chars.next();
                    consume_string_terminated(&mut chars);
                }
                // DCS / SOS / PM / APC: ESC (P | X | ^ | _) ... ST
                Some('P' | 'X' | '^' | '_') => {
                    chars.next();
                    consume_string_terminated(&mut chars);
                }
                // Charset designation: ESC ( <ch>, ESC ) <ch>, etc.
                Some('(' | ')' | '*' | '+' | '-' | '.' | '/') => {
                    chars.next();
                    let _ = chars.next();
                }
                // Standard 2-byte ESC sequence
                Some(next) if ('\x40'..='\x7e').contains(&next) => {
                    chars.next();
                }
                _ => {}
            },
            // 8-bit CSI
            '\u{009b}' => {
                consume_csi(&mut chars);
            }
            other => out.push(other),
        }
    }

    out
}

fn consume_csi(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    while let Some(&c) = chars.peek() {
        if ('\x30'..='\x3f').contains(&c) {
            chars.next();
        } else {
            break;
        }
    }
    while let Some(&c) = chars.peek() {
        if ('\x20'..='\x2f').contains(&c) {
            chars.next();
        } else {
            break;
        }
    }
    if let Some(&c) = chars.peek() {
        if ('\x40'..='\x7e').contains(&c) {
            chars.next();
        }
    }
}

fn consume_string_terminated(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    while let Some(c) = chars.next() {
        if c == '\x07' {
            break;
        }
        if c == '\x1b' && chars.peek() == Some(&'\\') {
            chars.next();
            break;
        }
    }
}

/// Standardized IPC error returned by all Tauri commands to the frontend.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IpcError {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl IpcError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        let cleaned_msg = strip_ansi_escapes(&message.into());
        Self {
            code: code.into(),
            message: cleaned_msg,
            detail: None,
        }
    }

    pub fn with_detail(
        code: impl Into<String>,
        message: impl Into<String>,
        detail: impl Into<String>,
    ) -> Self {
        let cleaned_msg = strip_ansi_escapes(&message.into()).trim().to_string();
        let cleaned_detail = strip_ansi_escapes(&detail.into()).trim().to_string();
        Self {
            code: code.into(),
            detail: if cleaned_detail.is_empty() || cleaned_detail == cleaned_msg {
                None
            } else {
                Some(cleaned_detail)
            },
            message: cleaned_msg,
        }
    }

    pub fn not_initialized(huma_home: &str) -> Self {
        Self::new(
            "NOT_INITIALIZED",
            format!("Huma is not initialized at \"{huma_home}\". Initialize Huma first."),
        )
    }

    pub fn invalid_input(message: impl Into<String>) -> Self {
        Self::new("INVALID_INPUT", message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new("NOT_FOUND", message)
    }

    pub fn io(context: impl Into<String>, err: impl fmt::Display) -> Self {
        Self::with_detail("IO_ERROR", context, err.to_string())
    }

    pub fn cli(message: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::with_detail("CLI_ERROR", message, detail)
    }

    pub fn git(message: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::with_detail("GIT_ERROR", message, detail)
    }

    pub fn updater(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(code, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new("INTERNAL_ERROR", message)
    }
}

impl fmt::Display for IpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(detail) = &self.detail {
            write!(f, "[{}] {}: {}", self.code, self.message, detail)
        } else {
            write!(f, "[{}] {}", self.code, self.message)
        }
    }
}

impl std::error::Error for IpcError {}

impl From<std::io::Error> for IpcError {
    fn from(err: std::io::Error) -> Self {
        Self::with_detail("IO_ERROR", "Filesystem operation failed", err.to_string())
    }
}

impl From<serde_json::Error> for IpcError {
    fn from(err: serde_json::Error) -> Self {
        Self::with_detail("PARSE_ERROR", "JSON serialization/parsing failed", err.to_string())
    }
}

pub type IpcResult<T> = Result<T, IpcError>;
