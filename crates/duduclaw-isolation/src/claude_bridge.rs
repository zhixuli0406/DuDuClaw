//! Distinct from the inherited FD protocol. The listener lives in a fresh run network namespace.
pub const VERSION: &str = "2.1.346";
pub const COMMAND: &str = "/runtime/duduclaw-mcp-bridge";
pub const FLAG: &str = "--claude-mcp-socket-v2";
pub const ADDRESS: &[u8] = b"duduclaw.claude.mcp.socket.v2";
pub const OFFER: u8 = 0x21;
pub const ACK: u8 = 0x22;
pub const STATUS: u8 = 10;
