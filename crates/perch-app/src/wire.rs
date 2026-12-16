//! Versioned payloads between the profile-owning TUI and the CLI.

use serde::{Deserialize, Serialize};

/// Profile IPC protocol version.
pub const VERSION: u32 = 1;
/// Maximum size for an IPC request; article listings are bounded by clients.
pub const MAX_REQUEST_BYTES: usize = 128 * 1024;

/// A request to execute CLI arguments in the profile owner.
#[derive(Debug, Serialize, Deserialize)]
pub struct Request {
    /// JSON-RPC envelope version.
    pub jsonrpc: String,
    /// IPC request identifier.
    pub id: u64,
    /// Public method name.
    pub method: String,
    /// Perch wire version.
    pub version: u32,
    /// Per-command arguments; the owning process supplies the profile.
    pub params: Vec<String>,
    /// Client working directory for resolving explicit file arguments.
    pub cwd: std::path::PathBuf,
}

impl Request {
    /// Build a versioned request with the given CLI arguments.
    pub fn command(id: u64, args: Vec<String>) -> Self {
        Self {
            jsonrpc: "2.0".into(),
            id,
            method: "cli".into(),
            version: VERSION,
            params: args,
            cwd: std::env::current_dir().unwrap_or_default(),
        }
    }

    /// Return whether this server understands the envelope.
    pub fn supported(&self) -> bool {
        self.jsonrpc == "2.0"
            && self.method == "cli"
            && self.version == VERSION
            && self.cwd.is_absolute()
    }
}

/// User-visible command result.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Output {
    /// Perch CLI exit code.
    pub code: u8,
    /// Fully formatted stdout, not a shell command.
    pub stdout: String,
    /// Diagnostics written to stderr.
    pub stderr: String,
}

impl Output {
    /// Create a result with a user-facing diagnostic.
    pub fn failure(code: u8, message: impl ToString) -> Self {
        Self {
            code,
            stdout: String::new(),
            stderr: message.to_string(),
        }
    }
}

/// A versioned reply with request correlation.
#[derive(Debug, Serialize, Deserialize)]
pub struct Reply {
    /// JSON-RPC envelope version.
    pub jsonrpc: String,
    /// Matching request ID.
    pub id: u64,
    /// Perch wire version.
    pub version: u32,
    /// Application command result.
    pub result: Output,
}

impl Reply {
    /// Wrap a command result.
    pub fn new(id: u64, result: Output) -> Self {
        Self {
            jsonrpc: "2.0".into(),
            id,
            version: VERSION,
            result,
        }
    }

    /// Check whether the reply belongs to this request.
    pub fn matches(&self, request: &Request) -> bool {
        self.jsonrpc == request.jsonrpc && self.version == request.version && self.id == request.id
    }
}
